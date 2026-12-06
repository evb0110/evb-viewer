<template>
    <div
        class="app-shell-root h-dvh min-w-0 flex flex-col bg-[var(--app-window-bg)]"
        :class="{'is-zen-mode': isFullscreen}"
    >
        <div
            v-if="showBrowserInstallHint"
            class="browser-install-hint"
        >
            <UIcon
                name="i-ph-download-simple"
                class="browser-install-icon"
            />
            <a
                :href="browserInstallUrl"
                target="_blank"
                rel="noreferrer"
                class="browser-install-link"
                @click="handleBrowserInstallHintClick"
            >
                {{ t('webApp.installDesktop') }}
                <UIcon
                    name="i-ph-arrow-up-right"
                    class="browser-install-link-icon"
                />
            </a>
            <span class="browser-install-divider" />
            <button
                type="button"
                class="browser-install-dismiss"
                :aria-label="t('webApp.dismissInstallDesktop')"
                @click="dismissBrowserInstallHint('manual')"
            >
                <UIcon
                    name="i-ph-x"
                    class="browser-install-dismiss-icon"
                />
            </button>
        </div>
        <!-- The window's Menu and More tools live in this row, beside whichever
             reader toolbar the active document shows, so they stay open while
             the workspace mounts and tabs change. -->
        <div
            v-show="!activeToolPage"
            class="editor-global-toolbar-shell"
            :data-collapse-tier="shellToolbarCollapseTier"
        >
            <div
                v-show="showShellMenus"
                class="shell-toolbar-menu shell-toolbar-menu--start"
            >
                <ToolbarAppMenu
                    v-model:open="shellToolbarAppMenuOpen"
                    :has-pdf="shellToolbarHasPdf"
                    :can-print="shellToolbarSnapshot.viewerCapabilities.print"
                    :can-save="shellToolbarSnapshot.canSave"
                    :can-save-as="shellToolbarSnapshot.viewerCapabilities.saveAs"
                    :can-repair-save="shellToolbarSnapshot.canRepairSave"
                    :can-optimize-pdf="shellToolbarSnapshot.canOptimizePdf"
                    :can-undo="shellToolbarSnapshot.canUndo"
                    :can-redo="shellToolbarSnapshot.canRedo"
                    :can-export-docx="shellToolbarSnapshot.canExportDocx"
                    :is-any-saving="shellToolbarSnapshot.isAnySaving"
                    :is-history-busy="shellToolbarSnapshot.isHistoryBusy"
                    :is-exporting-docx="shellToolbarSnapshot.isExportingDocx"
                    :is-preparing-print="shellToolbarSnapshot.isPreparingPrint"
                    :is-preparing-current-page-print="shellToolbarSnapshot.isPreparingCurrentPagePrint"
                    :is-djvu-mode="shellToolbarSnapshot.viewerCapabilities.conversionBanner"
                    :document-busy="shellToolbarDocumentBusy"
                    @combine-files="openCombinePage"
                    @convert-to-pdf="runFallbackWorkspaceCommand('handleConvertToPdf')"
                />
            </div>
            <ShellWorkspaceToolbar
                v-if="showShellToolbar"
                ref="shellToolbarRef"
                :snapshot="shellToolbarSnapshot"
                :has-pdf="shellToolbarHasPdf"
                :is-opening-document="isActiveTabOpening"
                :ocr-document-revision="shellToolbarOcrDocumentRevision"
                :ocr-popup-open="shellToolbarOcrPopupOpen"
                :ocr-working-copy-path="shellToolbarOcrWorkingCopyPath"
                :zoom-dropdown-open="shellToolbarZoomDropdownOpen"
                :page-dropdown-open="shellToolbarPageDropdownOpen"
                :is-fullscreen="isFullscreen"
                :fullscreen-supported="fullscreenSupported"
                v-on="fallbackToolbarCommandListeners"
                @update:ocr-popup-open="shellToolbarOcrPopupOpen = $event"
                @update:zoom-dropdown-open="shellToolbarZoomDropdownOpen = $event"
                @update:page-dropdown-open="shellToolbarPageDropdownOpen = $event"
                @update:zoom="shellToolbarZoom = $event"
                @update:zoom-mode="shellToolbarZoomMode = $event"
                @update:fit-mode="shellToolbarFitMode = $event"
                @update:view-mode="shellToolbarViewMode = $event"
                @open-file="handleFallbackToolbarOpenFile"
                @open-settings="openSettingsPage"
                @toggle-fullscreen="handleToggleFullscreen"
                @go-to-page="runFallbackWorkspaceCommand('handleGoToPage', [$event])"
            />
            <div
                v-show="!showShellToolbar"
                id="editor-global-toolbar-host"
                ref="globalToolbarHostRef"
                class="editor-global-toolbar-host"
            />
            <div
                v-show="showShellMenus"
                class="shell-toolbar-menu shell-toolbar-menu--end"
            >
                <AppUpdateToolbarButton
                    :status="updatesStatus"
                    @download="handleToolbarUpdateDownload"
                    @open-ready="showUpdateDialog"
                />
                <ToolbarOverflowMenu
                    v-model:open="shellToolbarOverflowMenuOpen"
                    :collapse-tier="shellToolbarCollapseTier"
                    :navigation-history-collapsed="shellToolbarNavigationHistoryCollapsed"
                    :can-toggle-sidebar="shellToolbarSnapshot.canToggleSidebar"
                    :has-pdf="shellToolbarHasPdf"
                    :scan-cleanup-disabled="shellToolbarSnapshot.scanCleanupDisabled"
                    :scan-cleanup-running="shellScanCleanupTrigger.running"
                    :scan-cleanup-label="shellScanCleanupTrigger.label"
                    :ocr-disabled="shellToolbarSnapshot.ocrTriggerDisabled"
                    :can-export-docx="shellToolbarSnapshot.canExportDocx"
                    :is-exporting-docx="shellToolbarSnapshot.isExportingDocx"
                    :can-use-assistant="assistantToggleShown"
                    :assistant-available="assistantPanelAvailable"
                    :assistant-open="assistantPanelOpen"
                    :assistant-label="t('assistant.toggle')"
                    :can-toggle-continuous-scroll="shellToolbarSnapshot.viewerCapabilities.continuousScroll"
                    :can-use-view-modes="shellToolbarSnapshot.viewerCapabilities.viewMode"
                    :show-sidebar="shellToolbarSnapshot.showSidebar"
                    :drag-mode="shellToolbarSnapshot.dragMode"
                    :continuous-scroll="shellToolbarSnapshot.continuousScroll"
                    :view-mode="shellToolbarSnapshot.viewMode"
                    :is-djvu-mode="shellToolbarSnapshot.viewerCapabilities.conversionBanner"
                    :is-fit-width-active="shellToolbarSnapshot.isFitWidthActive"
                    :is-fit-height-active="shellToolbarSnapshot.isFitHeightActive"
                    :is-capturing-region="shellToolbarSnapshot.isCapturingRegion"
                    :is-crop-selecting="shellToolbarSnapshot.isCropSelecting"
                    :is-placing-page-note="shellToolbarSnapshot.isPlacingPageNote"
                    :document-busy="shellToolbarDocumentBusy"
                    :surface="readerToolbarSurface"
                    :show-document-section="isDesktopRuntime"
                    can-combine-files
                    :can-print="shellToolbarSnapshot.viewerCapabilities.print"
                    :can-save="shellToolbarSnapshot.canSave"
                    :can-save-as="shellToolbarSnapshot.viewerCapabilities.saveAs"
                    :can-undo="shellToolbarSnapshot.canUndo"
                    :can-redo="shellToolbarSnapshot.canRedo"
                    :can-navigate-back="shellToolbarSnapshot.canNavigateBack === true"
                    :can-navigate-forward="shellToolbarSnapshot.canNavigateForward === true"
                    can-print-current-page
                    :can-convert-to-pdf="shellToolbarSnapshot.viewerCapabilities.conversionDialog"
                    :is-preparing-print="shellToolbarSnapshot.isPreparingPrint"
                    :is-preparing-current-page-print="shellToolbarSnapshot.isPreparingCurrentPagePrint"
                    :is-any-saving="shellToolbarSnapshot.isAnySaving"
                    :is-history-busy="shellToolbarSnapshot.isHistoryBusy"
                    :is-saving="shellToolbarSnapshot.isSaving"
                    :is-saving-as="shellToolbarSnapshot.isSavingAs"
                    :is-fullscreen="isFullscreen"
                    :fullscreen-supported="fullscreenSupported"
                    trigger-icon="i-ph-dots-three"
                    v-on="fallbackToolbarCommandListeners"
                    @open-file="handleFallbackToolbarOpenFile"
                    @open-ocr="runFallbackWorkspaceCommand('handleOpenOcr')"
                    @open-scan-cleanup="runFallbackWorkspaceCommand('handleOpenScanCleanup')"
                    @toggle-assistant="assistantPanel.toggle()"
                    @set-view-mode="handleShellToolbarOverflowSetViewMode($event, runFallbackWorkspaceCommand)"
                    @open-settings="openSettingsPage"
                    @combine-files="openCombinePage"
                    @convert-to-pdf="runFallbackWorkspaceCommand('handleConvertToPdf')"
                    @toggle-fullscreen="handleToggleFullscreen"
                />
            </div>
        </div>

        <div
            v-show="!activeToolPage"
            class="workspace-main-shell"
        >
            <EditorPanesHost
                :layout="layout"
                :panes="panes"
                :tabs="tabs"
                :active-pane-id="isShellActive ? activePaneId : null"
                :is-tab-transition-busy="isTabTransitionBusy"
                :tab-context-availability-by-pane="tabContextAvailabilityByPane"
                :start-section-by-tab-id="startSectionByTabId"
                :tab-lifecycle-by-id="tabLifecycleById"
                :document-sessions-by-tab-id="documentSessionsByTabId"
                :zen-mode="isFullscreen"
                :zen-active-tab-id="activeTabId"
                :is-fullscreen="isFullscreen"
                :fullscreen-supported="fullscreenSupported"
                :is-workspace-layout-resizing="isWorkspaceLayoutResizing"
                @activate-pane="activatePane"
                @activate-tab="activateTab"
                @close-tab="handleCloseTab"
                @new-tab="createTabInPane"
                @reorder-tab="moveTabWithinPane"
                @move-tab-direction="handleTabMoveDirection"
                @tab-context-command="handleTabContextCommand"
                @update-tab-start-section="setTabStartSection"
                @open-in-new-tab="handleOpenInNewTab"
                @request-close-tab="handleCloseTab"
                @open-settings="openSettingsPage"
                @toggle-fullscreen="handleToggleFullscreen"
                @update-split-ratio="setSplitRatio"
                @update-layout-resizing="isEditorDividerResizing = $event"
            />
            <AgentAssistantPanel
                v-if="assistantPanelEnabled && assistantPanelOpen && !isFullscreen"
                :chat-scope="assistantChatScope"
                :is-chat-scope-pending="assistantChatScopePending"
                :is-assistant-command-running="assistantCommandRunning"
                :has-active-document="assistantHasActiveDocument"
                :has-any-document="assistantHasAnyDocument"
                :active-document-name="assistantActiveDocumentName"
                :width="assistantPanelWidth"
                :is-resizing="isAssistantPanelResizing"
                @resize-start="startAssistantPanelResize"
                @close="assistantPanelOpen = false"
            />
        </div>

        <CombinePdfPage
            v-if="activeToolPage === 'combine'"
            :open-result="handleCombineOpenResult"
            @close="closeToolPage"
        />

        <!-- The window, not the active document, owns update progress, so it
             stays in place across tabs and on tool pages. -->
        <div class="editor-global-status-row">
            <div
                v-show="!activeToolPage"
                id="editor-global-status-host"
                class="editor-global-status-host"
            />
            <AppUpdateStatusItem
                ref="updateStatusItem"
                :status="updatesStatus"
                @download="updatesDialogBindings.handleDownloadUpdate"
                @open-ready="showUpdateDialog"
            />
        </div>
        <DirtyTabCloseDialog
            :open="dirtyTabCloseDialogOpen"
            :mode="dirtyTabCloseDialogMode"
            :target-name="dirtyTabCloseTargetName"
            @update:open="handleDirtyTabCloseDialogOpenUpdate"
            @discard="resolveDirtyTabCloseDialog('discard')"
            @save="resolveDirtyTabCloseDialog('save')"
        />
        <DocumentPasswordDialog />
        <UnencryptedSaveDialog
            :open="unencryptedSaveNoticeOpen"
            :dont-show-again="unencryptedSaveNoticeDontShowAgain"
            @update:open="handleUnencryptedSaveNoticeOpenUpdate"
            @update:dont-show-again="handleUnencryptedSaveNoticeDontShowAgainUpdate"
            @continue="confirmUnencryptedSaveNotice"
            @cancel="cancelUnencryptedSaveNotice"
        />
        <AppUpdatesDialog
            :open="updatesDialogOpen"
            :phase="updatesDialog.phase"
            :title="updatesDialogBindings.updatesDialogTitle"
            :description="updatesDialogBindings.updatesDialogDescription"
            :available="updatesDialog.kind === 'available'"
            :ready="updatesDialog.kind === 'ready'"
            @update:open="handleUpdatesDialogOpenUpdate"
            @defer="updatesDialogBindings.handleDeferUpdate"
            @download="updatesDialogBindings.handleDownloadUpdate"
            @skip="updatesDialogBindings.handleSkipUpdate"
            @install="updatesDialogBindings.handleInstallUpdate"
        />
    </div>
</template>
<script setup lang="ts">
import {useCanUseScanCleanup} from '@app/composables/useCanUseScanCleanup';
import {rememberReadingView} from '@app/modules/workspace-shell/document-sessions/recentReadingView';
import {useEventListener} from '@vueuse/core';
import {guardAsync} from '@app/utils/asyncGuard';
import {createDisposalFlag} from '@app/utils/createDisposalFlag';
import {resolveAppWindowTitle} from '@app/utils/appWindowTitle';
import {traceRendererStartup} from '@app/utils/traceRendererStartup';
import {syncBrowserWindowTitle} from '@app/platform/browserWindowTabs';
import {setBrowserExtensionAutoHandBackGuard} from '@app/platform/browserExtensionLaunch';
import AppUpdateToolbarButton from '@app/modules/workspace-shell/components/AppUpdateToolbarButton.vue';
import AppUpdateStatusItem from '@app/modules/workspace-shell/components/AppUpdateStatusItem.vue';
import AppUpdatesDialog from '@app/modules/workspace-shell/components/AppUpdatesDialog.vue';
import DirtyTabCloseDialog from '@app/modules/workspace-shell/components/DirtyTabCloseDialog.vue';
import DocumentPasswordDialog from '@app/modules/workspace-shell/components/DocumentPasswordDialog.vue';
import UnencryptedSaveDialog from '@app/modules/workspace-shell/components/UnencryptedSaveDialog.vue';
import EditorPanesHost from '@app/modules/workspace-shell/components/EditorPanesHost.vue';
import ShellWorkspaceToolbar from '@app/modules/workspace-shell/components/ShellWorkspaceToolbar.vue';
import ToolbarAppMenu from '@app/components/toolbar/ToolbarAppMenu.vue';
import ToolbarOverflowMenu from '@app/components/toolbar/ToolbarOverflowMenu.vue';
import {useCanUseOcr} from '@app/composables/useCanUseOcr';
import {createReaderToolbarSurface} from '@app/utils/readerCommandSurface';
import {useAppShellDirectionalTabs} from '@app/modules/workspace-shell/composables/useAppShellDirectionalTabs';
import {useAppShellLifecycle} from '@app/modules/workspace-shell/composables/useAppShellLifecycle';
import {useAppShellTabLifecycle} from '@app/modules/workspace-shell/composables/useAppShellTabLifecycle';
import {createWorkspaceLayoutChange} from '@app/modules/workspace-shell/composables/workspaceLayoutChange';
import {useAppShellUpdatesDialog} from '@app/modules/workspace-shell/composables/useAppShellUpdatesDialog';
import {useAppShellWorkspaceRouting} from '@app/modules/workspace-shell/composables/useAppShellWorkspaceRouting';
import {useExternalFileDrop} from '@app/modules/workspace-shell/composables/useExternalFileDrop';
import {useDirtyTabCloseDialog} from '@app/modules/workspace-shell/composables/useDirtyTabCloseDialog';
import {useNativeWindowCloseHandshake} from '@app/modules/workspace-shell/composables/useNativeWindowCloseHandshake';
import {useShellWorkspaceToolbar} from '@app/modules/workspace-shell/composables/useShellWorkspaceToolbar';
import {useAppShellMenuSync} from '@app/modules/workspace-shell/composables/useMenuSync';
import {useWorkspaceShellState} from '@app/modules/workspace-shell/composables/useWorkspaceShellState';
import {useWorkspaceDocumentSessions} from '@app/modules/workspace-shell/document-sessions/useWorkspaceDocumentSessions';
import {documentViewDetachKey} from '@app/modules/workspace-shell/documentViewContext';
import {describeTabDocument, snapshotOccupiesTab} from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import {useWorkspaceToolbarContentPresence} from '@app/modules/workspace-shell/composables/useWorkspaceToolbarContentPresence';
import {useTabsShellBindings} from '@app/modules/workspace-shell/composables/useTabsShellBindings';
import {useAgentWorkspaceSnapshot} from '@app/modules/workspace-shell/composables/useAgentWorkspaceSnapshot';
import {useAssistantPanelResize} from '@app/modules/workspace-shell/composables/useAssistantPanelResize';
import {useAssistantChatScope} from '@app/modules/workspace-shell/composables/useAssistantChatScope';
import {provideAppUpdates} from '@app/composables/useAppUpdates';
import {provideAssistantPanel} from '@app/composables/useAssistantPanel';
import {useRuntimeEnvironment} from '@app/composables/useRuntimeEnvironment';
import {useEditorPanesManager} from '@app/modules/workspace-shell/composables/useEditorPanesManager';
import {useWorkspaceRestoreTracker} from '@app/modules/workspace-shell/composables/useWorkspaceRestoreTracker';
import {installAppShellE2EHooks} from '@app/modules/workspace-shell/automation/installAppShellE2EHooks';
import {isAutomationSession} from '@app/utils/isAutomationSession';
import {hasNoShortcutModifiers} from '@app/utils/shortcutKey';
import {useAppShellResilience} from '@app/modules/workspace-shell/composables/useAppShellResilience';
import {useWorkspaceMemoryPressureMonitor} from '@app/modules/workspace-shell/composables/useWorkspaceMemoryPressureMonitor';
import {useUnencryptedSaveNotice} from '@app/modules/workspace-shell/composables/useUnencryptedSaveNotice';
import {useAppShellToolPages} from '@app/modules/workspace-shell/composables/useAppShellToolPages';
import {useWindowTabTransfers} from '@app/modules/workspace-shell/composables/useWindowTabTransfers';
import {useBrowserInstallHint} from '@app/modules/workspace-shell/composables/useBrowserInstallHint';
import {useBrowserDirtyUnloadGuard} from '@app/modules/workspace-shell/composables/useShutdownSaveFlushReporting';
import {useDirectOpenAutomationDispatcherShell} from '@app/modules/workspace-shell/automation/directOpenAutomationDispatcher';
import {
    describeScanCleanupTrigger,
    flushScanCleanupDocumentPreferencesStore,
    flushScanCleanupPreferencesStore,
} from '@app/modules/scan-cleanup/public/runtime';
import {resolveTabLifecycleStates} from '@app/modules/workspace-shell/tabs/resolveTabLifecycleStates';
import {createFallbackToolbarCommandListeners} from '@app/modules/workspace-shell/expose/createFallbackToolbarCommandListeners';
import {useScanCleanupRunCoordinator} from '@app/modules/workspace-shell/composables/useScanCleanupRunCoordinator';
import {pruneStartSectionByTabId} from '@app/modules/workspace-shell/tabs/pruneStartSectionByTabId';
import type {TStartSection} from '@app/types/startSection';
import type {IHostZenModeState} from '@contracts/hostPlatformFeature';
import {getHostCapability} from '@app/utils/getHostCapability';
import {getDocumentWindowCapability} from '@app/utils/platformDocuments';
traceRendererStartup('index.vue script setup start');
useDirectOpenAutomationDispatcherShell();
// User-initiated surfaces load on first open; split policy: warmupDesktopViewerChunks.ts.
const AgentAssistantPanel = defineAsyncComponent(() =>
    import('@app/modules/agent-panel/public/component-exports/agentAssistantPanel').then((module) => module.AgentAssistantPanel),
);
const CombinePdfPage = defineAsyncComponent(() => import('@app/modules/combine/public').then((module) => module.CombinePdfPage));
const editorPanesManager = useEditorPanesManager({isTabEmpty: (tabId) => isTabEmpty(tabId)});
const {
    panes,
    tabs,
    layout,
    activePaneId,
    activeTabId,
    stagedTabIds,
    selectableTabs,
    restoreWorkspaceCheckpointGraph,
    ensureAtLeastOneTab,
    getPaneById,
    getTabById,
    getPaneByTabId,
    activatePane,
    activateTab: activateEditorTab,
    createTab,
    closeTab,
    moveTabWithinPane,
    splitPane,
    closePane,
    setSplitRatio,
    findDirectionalPane,
    moveTabToPane,
} = editorPanesManager;
ensureAtLeastOneTab();
const {t} = useTypedI18n();
const {settings: appSettings, save: saveAppSettings, updateSetting} = useSettings();

async function flushDesktopSettings() {
    if (!(await saveAppSettings())) {
        return false;
    }
    try {
        await flushScanCleanupDocumentPreferencesStore();
        await flushScanCleanupPreferencesStore();
        return true;
    } catch {
        return false;
    }
}
const {unencryptedSaveNoticeOpen, unencryptedSaveNoticeDontShowAgain, confirmUnencryptedSaveNotice, cancelUnencryptedSaveNotice} =
    useUnencryptedSaveNotice();

function handleUnencryptedSaveNoticeOpenUpdate(open: boolean) {
    if (!open) {
        cancelUnencryptedSaveNotice();
    }
}

function handleUnencryptedSaveNoticeDontShowAgainUpdate(value: boolean) {
    unencryptedSaveNoticeDontShowAgain.value = value;
}
const activeToolPage = ref<'combine' | null>(null);
const isShellActive = ref(true);
onActivated(() => {
    isShellActive.value = true;
});
onDeactivated(() => {
    isShellActive.value = false;
});
const startSectionByTabId = ref<Record<string, TStartSection>>({});
const isStartupOpenClaimPending = ref(true);
const {isBrowserRuntime, isDesktopRuntime} = useRuntimeEnvironment();
const {browserInstallUrl, dismissBrowserInstallHint, handleBrowserInstallHintClick, showBrowserInstallHint} = useBrowserInstallHint({
    isBrowserRuntime,
});
const isFullscreen = ref(false);
const {
    panelWidth: assistantPanelWidth,
    isResizingPanel: isAssistantPanelResizing,
    startPanelResize: startAssistantPanelResize,
} = useAssistantPanelResize();
// A divider drag and a split or collapse fence the views apart: one ending does not end the other.
const isEditorDividerResizing = ref(false);
const isEditorLayoutChanging = ref(false);
const isWorkspaceLayoutResizing = computed(
    () => isAssistantPanelResizing.value || isEditorDividerResizing.value || isEditorLayoutChanging.value,
);
const fullscreenSupported = ref(true);
let zenModeRequestInFlight = false;
const workspaceMemoryBudget = useWorkspaceMemoryPressureMonitor();
const tabActivationOrder = ref<string[]>([]);
watch(
    [activeTabId, tabs],
    ([tabId, nextTabs], previous) => {
        const prevTabId = previous?.[0];
        const prevTabs = previous?.[1];
        let nextOrder = tabActivationOrder.value;
        if (tabId && tabId !== prevTabId) {
            nextOrder = [tabId, ...nextOrder.filter((candidate) => candidate !== tabId)];
        }
        if (prevTabs !== undefined && nextTabs !== prevTabs) {
            const tabIds = new Set(nextTabs.map((tab) => tab.id));
            nextOrder = nextOrder.filter((candidate) => tabIds.has(candidate));
            const nextStartSectionByTabId = pruneStartSectionByTabId(startSectionByTabId.value, nextTabs);
            if (nextStartSectionByTabId !== startSectionByTabId.value) {
                startSectionByTabId.value = nextStartSectionByTabId;
            }
        }
        if (nextOrder !== tabActivationOrder.value) {
            tabActivationOrder.value = nextOrder;
        }
    },
    {immediate: true},
);
const tabLifecycleById = computed(() =>
    Object.fromEntries(
        resolveTabLifecycleStates({
            activationOrder: tabActivationOrder.value,
            panes: panes.value,
            stagedTabIds: stagedTabIds.value,
            policy: appSettings.value.tabMemoryPolicy,
            tabs: tabs.value,
            documentTabIds: new Set(
                Object.entries(documentSessionsByTabId.value).flatMap(([tabId, session]) =>
                    snapshotOccupiesTab(session.snapshot.value) ? [tabId] : [],
                ),
            ),
            dirtyTabIds: new Set(
                Object.entries(documentSessionsByTabId.value).flatMap(([tabId, session]) => (session.snapshot.value.dirty ? [tabId] : [])),
            ),
            openingTabIds: new Set(
                Object.entries(documentSessionsByTabId.value).flatMap(([tabId, session]) => {
                    const tx = session.snapshot.value.activeTransaction;
                    return tx !== null && tx.kind !== 'close' ? [tabId] : [];
                }),
            ),
            tier: workspaceMemoryBudget.value.deviceTier,
            targetWarmViewers: workspaceMemoryBudget.value.targetWarmViewers,
        }).map((state) => [state.tabId, state]),
    ),
);
const workspaceRestoreTracker = useWorkspaceRestoreTracker();
const {
    checkForUpdates,
    closeDialog: closeUpdatesDialog,
    deferUpdate,
    dialog: updatesDialog,
    dialogOpen: updatesDialogOpen,
    dialogVersion: updatesDialogVersion,
    dispose: disposeAppUpdates,
    downloadUpdate,
    ensureInitialized: ensureUpdatesInitialized,
    installUpdateNow,
    showUpdateDialog,
    skipUpdateVersion,
    status: updatesStatus,
} = provideAppUpdates();
const documentSessions = useWorkspaceDocumentSessions({
    activeTabId,
    tabs,
});
// Opening another file in a view of a shared document gives that tab a
// document of its own; the open runs in the tab's new workspace.
provide(documentViewDetachKey, async (tabId, open, handoffDjvuPaths) => {
    const releases = (handoffDjvuPaths ?? []).map((path) => documentSessions.retainDjvuSource(path));
    try {
        await rememberReadingView(documentSessions.getSession(tabId), tabId);
        const workspace = documentSessions.detachView(tabId) ? await documentSessions.getView(tabId)?.whenMounted() : null;
        if (workspace) {
            await open(workspace);
        }
    } finally {
        for (const release of releases) {
            release();
        }
    }
});
const {
    activeDocumentSession,
    activeDocumentView,
    activeWorkspace,
    documentSessionsByTabId,
    getSession: getDocumentSession,
    workspaceRefs,
} = documentSessions;
const {
    dirtyTabCloseDialogOpen,
    dirtyTabCloseDialogMode,
    dirtyTabCloseTargetName,
    requestDirtyTabCloseConfirmation,
    requestDirtyWindowCloseConfirmation,
    resolveDirtyTabCloseDialog,
} = useDirtyTabCloseDialog({getSession: getDocumentSession});
const changeWorkspaceLayout = createWorkspaceLayoutChange({
    setWorkspaceLayoutResizing: (value) => {
        isEditorLayoutChanging.value = value;
    },
    documentSessionsByTabId,
});
useNativeWindowCloseHandshake({
    documentSessionsByTabId,
    flushSettings: flushDesktopSettings,
    requestDirtyCloseConfirmation: requestDirtyWindowCloseConfirmation,
});
useBrowserDirtyUnloadGuard(
    () => isBrowserRuntime.value && Object.values(documentSessionsByTabId.value).some((session) => session.snapshot.value.dirty),
);
const cleanupExtensionAutoHandBackGuard = setBrowserExtensionAutoHandBackGuard(
    () => tabs.value.length <= 1 && !Object.values(documentSessionsByTabId.value).some((session) => session.snapshot.value.dirty),
);
const globalToolbarHostRef = ref<HTMLElement | null>(null);
const shellToolbarRef = ref<{$el: HTMLElement} | null>(null);
const {hasWorkspaceToolbarContent, workspaceToolbar} = useWorkspaceToolbarContentPresence(globalToolbarHostRef);
function activateTab(paneId: string, tabId: string) {
    activateEditorTab(paneId, tabId);
}
const activeTabDocument = computed(() => {
    const session = activeDocumentSession.value;
    return session ? describeTabDocument(session.snapshot.value) : null;
});
const {
    hasActiveDocument: assistantHasActiveDocument,
    hasAnyDocument: assistantHasAnyDocument,
    activeDocumentName: assistantActiveDocumentName,
    chatScopePending: assistantChatScopePending,
    chatScope: assistantChatScope,
    commandRunning: assistantCommandRunning,
} = useAssistantChatScope({
    activeTabId,
    tabs,
    activeDocumentSession,
    activeTabDocument,
    isTabEmpty,
    // Read lazily: the command owner is set up further down.
    isScopedCommandRunning: (tabId) => isScopedCommandRunning(tabId),
});
const assistantPanelEnabled = computed(() => isDesktopRuntime.value && appSettings.value.assistantPanelEnabled);
const assistantPanel = provideAssistantPanel({
    isEnabled: computed(() => assistantPanelEnabled.value && !isFullscreen.value),
    hasActiveDocument: assistantHasActiveDocument,
});
const {isAvailable: assistantPanelAvailable, isEnabled: assistantToggleShown, isOpen: assistantPanelOpen} = assistantPanel;
watch(assistantPanelEnabled, (enabled) => {
    if (!enabled) {
        assistantPanelOpen.value = false;
    }
});
const shellState = useWorkspaceShellState({
    activeDocumentSession,
    activeDocumentView,
    tabs,
});
const {
    isTabTransitionBusy,
    enqueueTabTransition,
    removeTabFromState,
    cleanupEmptyPanes,
    isSingletonPlaceholderCloseBlocked,
    resolveTabForAction,
    closeTabInState,
    handoffActiveTabBeforeClose,
    handleCloseTab,
} = useAppShellTabLifecycle({
    panes,
    tabs,
    activePaneId,
    activeTabId,
    documentSessionsByTabId,
    workspaceRestoreTracker,
    getPaneById,
    getTabById,
    getPaneByTabId: (tabId) => (tabId ? getPaneByTabId(tabId) : null),
    activatePane,
    activateTab,
    closeTab,
    closePane,
    requestDirtyTabCloseConfirmation,
    changeWorkspaceLayout,
});
const {listeners: fallbackToolbarCommandListeners, run: runFallbackWorkspaceCommand} =
    createFallbackToolbarCommandListeners(activeWorkspace);
function handleToggleFullscreen() {
    if (!fullscreenSupported.value || (!isFullscreen.value && !shellState.activeWorkspaceHasDocument.value)) {
        return;
    }
    setZenMode(!isFullscreen.value);
}
function applyZenModeState(state: IHostZenModeState) {
    fullscreenSupported.value = state.supported;
    isFullscreen.value = state.active;
}

function setZenMode(active: boolean) {
    if (zenModeRequestInFlight || active === isFullscreen.value) {
        return;
    }

    const previousActive = isFullscreen.value;
    if (active) {
        isFullscreen.value = true;
    }
    zenModeRequestInFlight = true;

    guardAsync(
        getHostCapability()
            .setZenMode(active)
            .then(applyZenModeState)
            .catch((error: unknown) => {
                isFullscreen.value = previousActive;
                throw error;
            })
            .finally(() => {
                zenModeRequestInFlight = false;
            }),
        {
            category: 'user-visible-operation',
            scope: 'shell',
            message: 'Failed to toggle zen mode',
        },
    );
}

useEventListener(
    computed(() => (isShellActive.value ? window : undefined)),
    'keydown',
    (event: KeyboardEvent) => {
        if (event.key !== 'Escape' || event.isComposing || !hasNoShortcutModifiers(event) || !isFullscreen.value) {
            return;
        }

        event.preventDefault();
        event.stopPropagation();
        setZenMode(false);
    },
    {capture: true},
);

let unsubscribeZenModeChange: (() => void) | null = null;
const shellRootLifecycle = createDisposalFlag();
// Keep hook disposal paired with the component instance during dev HMR.
let cleanupAppShellE2EHooks: (() => void) | null = null;

onMounted(() => {
    guardAsync(
        (async () => {
            await getHostCapability().getZenModeState().then(applyZenModeState);
            if (shellRootLifecycle.isDisposed()) {
                return;
            }
            const unsubscribe = getHostCapability().onZenModeChange(applyZenModeState);
            if (shellRootLifecycle.isDisposed()) {
                unsubscribe();
                return;
            }
            unsubscribeZenModeChange = unsubscribe;
        })(),
        {
            category: 'background-diagnostic',
            scope: 'shell',
            message: 'Failed to read zen mode state',
        },
    );

    if (isAutomationSession()) {
        cleanupAppShellE2EHooks = installAppShellE2EHooks({
            setTabMemoryPolicy: (policy) => {
                updateSetting('tabMemoryPolicy', policy);
            },
        });
    }
});

onUnmounted(() => {
    shellRootLifecycle.dispose();
    cleanupExtensionAutoHandBackGuard();
    disposeAppUpdates();
    unsubscribeZenModeChange?.();
    unsubscribeZenModeChange = null;
    cleanupAppShellE2EHooks?.();
    cleanupAppShellE2EHooks = null;
});

const {
    shellToolbarAppMenuOpen,
    shellToolbarCollapseTier,
    shellToolbarNavigationHistoryCollapsed,
    shellToolbarDocumentBusy,
    shellToolbarFitMode,
    shellToolbarHasPdf,
    isActiveTabOpening,
    shellToolbarOcrDocumentRevision,
    shellToolbarOcrPopupOpen,
    shellToolbarOcrWorkingCopyPath,
    shellToolbarOverflowMenuOpen,
    shellToolbarPageDropdownOpen,
    shellToolbarSnapshot,
    shellToolbarViewMode,
    shellToolbarZoom,
    shellToolbarZoomMode,
    shellToolbarZoomDropdownOpen,
    handleShellToolbarOverflowSetViewMode,
    showShellMenus,
    showShellToolbar,
} = useShellWorkspaceToolbar({
    activeDocumentSession,
    activeDocumentView,
    hasWorkspaceToolbarContent,
    fallbackToolbar: computed(() => shellToolbarRef.value?.$el ?? null),
    workspaceToolbar,
    assistantToggleShown,
    isToolbarHidden: () => !isShellActive.value || activeToolPage.value !== null || isFullscreen.value,
});
const canUseOcr = useCanUseOcr();
const canUseScanCleanup = useCanUseScanCleanup();
const readerToolbarSurface = computed(() =>
    createReaderToolbarSurface({
        ocr: canUseOcr.value,
        scanCleanup: canUseScanCleanup.value,
    }),
);
const shellScanCleanupTrigger = computed(() =>
    describeScanCleanupTrigger(shellToolbarOcrWorkingCopyPath.value, shellToolbarSnapshot.value.totalPages, t),
);

const updatesDialogBindings = reactive(
    useAppShellUpdatesDialog({
        updatesStatus,
        updatesDialog,
        checkForUpdates,
        updatesDialogVersion,
        closeUpdatesDialog,
        deferUpdate,
        downloadUpdate,
        skipUpdateVersion,
        installUpdateNow,
    }),
);

// The toolbar Download button leaves once the download starts, so keyboard
// focus follows the download to its status item.
const updateStatusItem = useTemplateRef<InstanceType<typeof AppUpdateStatusItem>>('updateStatusItem');
let focusUpdateStatusOnDownload = false;
function handleToolbarUpdateDownload() {
    focusUpdateStatusOnDownload = true;
    updatesDialogBindings.handleDownloadUpdate();
}
watch(
    () => updatesStatus.value.phase,
    async (phase) => {
        if (!focusUpdateStatusOnDownload || phase === 'available') {
            return;
        }
        focusUpdateStatusOnDownload = false;
        if (phase === 'downloading') {
            await nextTick();
            updateStatusItem.value?.focus();
        }
    },
);

const {handleIncomingTabTransfer, moveTabToNewWindow, moveTabToWindow, mergeWindowInto} = useWindowTabTransfers({
    activePaneId,
    panes,
    tabs,
    layout,
    createTab,
    getPaneById,
    getTabById,
    getPaneByTabId,
    activatePane,
    activateTab,
    removeTabFromState,
    cleanupEmptyPanes,
    closeTabInState,
    documentSessions,
    workspaceRestoreTracker,
    handleCloseTab,
    handoffActiveTabBeforeClose,
});
const {
    createTabInPane,
    handleFallbackToolbarOpenFile,
    handleOpenInNewTab,
    openResultInAppropriateTab,
    openPathInAppropriateTab,
    openPathsInAppropriateTab,
    beginOpenPathsInAppropriateTab,
    handleWindowTabsAction,
} = useAppShellWorkspaceRouting({
    activePaneId,
    activeTabId,
    documentSessions,
    tabLifecycleById,
    createTab,
    getTabById,
    removeTabFromState,
    resolveTabForAction,
    handleCloseTab,
    moveTabToNewWindow,
    moveTabToWindow,
    mergeWindowInto,
});
function setTabStartSection(tabId: string, section: TStartSection) {
    startSectionByTabId.value = {
        ...startSectionByTabId.value,
        [tabId]: section,
    };
}

function isTabEmpty(tabId: string) {
    const session = getDocumentSession(tabId);
    return !session || !snapshotOccupiesTab(session.snapshot.value);
}

function findEmptyTab() {
    return (
        [getTabById(activeTabId.value), ...tabs.value].find((tab) => tab && !workspaceRestoreTracker.has(tab.id) && isTabEmpty(tab.id)) ??
        null
    );
}
function activateTabById(tabId: string) {
    const pane = getPaneByTabId(tabId);
    if (!pane) {
        return;
    }

    activateTab(pane.paneId, tabId);
}

const {recentFiles, isResolved: recentFilesResolved, loadRecentFiles, clearRecentFiles} = useRecentFiles();

const {isScopedCommandRunning} = useAgentWorkspaceSnapshot({
    panes,
    tabs,
    layout,
    activePaneId,
    activeTabId,
    recentFiles,
    recentFilesResolved,
    documentSessionsByTabId,
    getPaneByTabId,
    activateTab,
});

const {persistCheckpointNow} = useAppShellResilience(
    {
        enabled: isDesktopRuntime,
        editorPanesManager,
        documentSessionsByTabId,
    },
    isStartupOpenClaimPending,
);
useScanCleanupRunCoordinator(
    activeWorkspace,
    handleOpenInNewTab,
    isStartupOpenClaimPending,
    t,
    documentSessionsByTabId,
    activateTabById,
    persistCheckpointNow,
    editorPanesManager.captureForeground,
);

const {closeToolPage, handleCombineOpenResult, openCombinePage, openSettingsPage} = useAppShellToolPages({
    activePaneId,
    activeToolPage,
    activateTabById,
    createTab,
    findEmptyTab,
    openResultInAppropriateTab,
    setTabStartSection,
});
const {
    tabContextAvailabilityByPane,
    splitEditorEmpty,
    handleTabContextCommand,
    handleTabMoveDirection,
    cleanup: cleanupDirectionalTabs,
} = useAppShellDirectionalTabs({
    activePaneId,
    panes,
    tabs,
    documentSessionsByTabId,
    isTabTransitionBusy,
    getPaneById,
    findDirectionalPane,
    splitPane,
    moveTabToPane,
    createTab,
    activatePane,
    activateTab,
    linkDocumentView: documentSessions.linkView,
    isSingletonPlaceholderCloseBlocked,
    enqueueTabTransition,
    changeWorkspaceLayout,
    moveTabToNewWindow,
    moveTabToWindow,
    handleCloseTab,
});

useAppShellMenuSync({
    activeDocumentSession,
    activeDocumentView,
    activePaneId,
    assistantPanelEnabled,
    shellState,
    tabContextAvailabilityByPane,
    tabs,
});

const {cleanup: cleanupExternalFileDrop} = useExternalFileDrop({
    openPathsInAppropriateTab,
    isEnabled: computed(() => activeToolPage.value === null),
});

const windowTitle = computed(() =>
    resolveAppWindowTitle({
        appTitle: t('app.title'),
        webTitle: t('app.webTitle'),
        fileName: activeTabDocument.value?.fileName ?? null,
        isBrowserRuntime: isBrowserRuntime.value,
    }),
);

watch(
    windowTitle,
    (nextTitle) => {
        if (!import.meta.client) {
            return;
        }

        if (isBrowserRuntime.value) {
            if (typeof document === 'undefined' || document.title === nextTitle) {
                return;
            }

            document.title = nextTitle;
            syncBrowserWindowTitle();
            return;
        }

        guardAsync(
            (async () => {
                await getDocumentWindowCapability().setWindowTitle(nextTitle);
            })(),
            {
                category: 'background-diagnostic',
                scope: 'window-title',
                message: 'Failed to sync window title',
            },
        );
    },
    {immediate: true},
);

useTabsShellBindings({
    isActive: isShellActive,
    tabs: selectableTabs,
    workspaceRefs,
    activeTabId,
    activeWorkspace,
    createTab: () => {
        return createTab({activate: true});
    },
    activateTab: (tabId) => {
        const pane = getPaneByTabId(tabId);
        if (pane) {
            activateTab(pane.paneId, tabId);
        }
    },
    handleCloseTab: async (tabId) => {
        const pane = getPaneByTabId(tabId);
        if (!pane) {
            return;
        }
        await handleCloseTab(pane.paneId, tabId);
    },
    handleFallbackToolbarOpenFile,
    openPathInAppropriateTab,
    openPathsInAppropriateTab,
    beginOpenPathsInAppropriateTab,
    restoreWorkspaceCheckpointGraph,
    documentSessions,
    clearRecentFiles,
    loadRecentFiles,
    isStartupOpenClaimPending,
    checkForUpdates,
    openNewPane: splitEditorEmpty,
    canOpenNewPane: (direction) =>
        activePaneId.value !== null && tabContextAvailabilityByPane.value[activePaneId.value]?.splitEmpty[direction] === true,
    handleWindowTabsAction,
    toggleAssistant: () => assistantPanel.toggle(),
});
function handleDirtyTabCloseDialogOpenUpdate(open: boolean) {
    if (!open) {
        resolveDirtyTabCloseDialog('cancel');
    }
}

function handleUpdatesDialogOpenUpdate(open: boolean) {
    if (!open) {
        closeUpdatesDialog();
    }
}

traceRendererStartup('index.vue setup wiring complete');
useAppShellLifecycle({
    cleanupEmptyPanes,
    ensureUpdatesInitialized: async () => {
        await ensureUpdatesInitialized();
    },
    handleIncomingTabTransfer,
    cleanupDirectionalTabs,
    cleanupExternalFileDrop,
});
</script>
<style scoped src="./AppShellRoot.css"></style>
