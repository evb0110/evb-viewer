<template>
    <div
        class="app-shell-root"
        :class="{ 'is-zen-mode': isFullscreen }"
    >
        <WindowMenuButton v-if="mounted && integratedTitleBar && hostSnapshot.platform !== 'darwin' && !isFullscreen" />
        <!-- Keep the menu mount stable across document and pane changes. A
             wide browser window shares its file row with the tab strip. -->
        <div
            id="editor-global-menubar-host"
            ref="menubarHost"
            v-show="wideMenus"
        />
        <div
            class="editor-global-toolbar-shell"
            :role="isCompactViewport && shellMenusShown ? 'banner' : undefined"
            :data-shell-menus="shellMenusShown"
            :data-inline-menu="isBrowserShellRoute && shellMenusShown && !wideMenus"
            :data-shell-document="shellToolbarHasPdf"
            :class="{ 'is-immersive-chrome-hidden': hideImmersiveToolbar || isCompactSidebarOverlay }"
            :inert="hideImmersiveToolbar || isCompactSidebarOverlay"
            :aria-hidden="isCompactSidebarOverlay ? 'true' : undefined"
        >
            <div
                v-show="shellMenusShown && !wideMenus"
                class="shell-toolbar-menu shell-toolbar-menu--start"
            >
                <!-- The desktop window menu replaces it; mounting it there would only load recent files. -->
                <ToolbarAppMenu
                    v-if="isBrowserShellRoute"
                    v-model:open="shellToolbarAppMenuOpen"
                    :wide="wideMenus"
                    :fullscreen-supported="fullscreenSupported"
                    :is-capturing-region="shellToolbarSnapshot.isCapturingRegion"
                    @open-settings="openSettingsPage"
                    @toggle-fullscreen="handleToggleFullscreen"
                    :has-pdf="shellToolbarHasPdf"
                    :save-label="shellToolbarSnapshot.localPdfSaveKey ? t(shellToolbarSnapshot.localPdfSaveKey) : undefined"
                    :share-pdf-state="shellToolbarSnapshot.sharePdfState"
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
                    :is-djvu-mode="shellToolbarSnapshot.viewerCapabilities.conversionBanner"
                    :document-busy="shellToolbarDocumentBusy || shellToolbarMutationLocked"
                    :compact-tab-groups="compactTabGroups"
                    @activate-tab="activateTab"
                    @close-tab="handleCloseTab"
                    @new-tab="activePaneId && createTabInPane(activePaneId)"
                    :compact-app-commands="compactAppCommands"
                    @combine-files="openCombinePage"
                    @convert-to-pdf="windowMenuListeners['convert-to-pdf']"
                />
            </div>
            <PdfDocumentIdentity
                v-if="isBrowserShellRoute"
                :has-document="shellToolbarHasPdf"
                :title="shellToolbarSnapshot.documentTitle"
                :save-state="shellToolbarSnapshot.saveDotState"
                :save-label="shellToolbarSnapshot.saveDotAriaLabel"
            />
            <button
                v-if="isBrowserShellRoute && shellToolbarHasPdf"
                type="button"
                class="compact-shell-button"
                data-compact-search-trigger
                :aria-label="t('menu.find')"
                :disabled="!activeWorkspace || shellToolbarDocumentBusy"
                @click="windowMenuListeners['open-search']"
                ><AppIcon name="i-ph-magnifying-glass"
            /></button>
            <div
                id="editor-global-search-host"
                :data-open="shellToolbarSnapshot.compactSearchOpen"
            />
            <!-- One reader toolbar for the window: the active view lends it its
                 state and commands, so switching tabs rebinds it in place. Scan
                 Cleanup teleports its own toolbar into the same host. -->
            <div
                id="editor-global-toolbar-host"
                class="editor-global-toolbar-host"
            >
                <WorkspacePdfToolbarView
                    v-show="shellMenusShown"
                    v-bind="readerToolbarState"
                    :toolbar-surface="readerToolbarSurface"
                    v-model:equalize-page-widths="equalizePageWidths"
                    :is-fullscreen="isFullscreen"
                    :fullscreen-supported="fullscreenSupported"
                    v-on="readerToolbarListeners"
                    @open-search="windowMenuListeners['open-search']"
                    @open-settings="openSettingsPage"
                    @toggle-fullscreen="handleToggleFullscreen"
                />
            </div>
            <div
                v-show="shellMenusShown"
                class="shell-toolbar-menu shell-toolbar-menu--end"
            >
                <ToolbarOverflowMenu
                    v-model:open="shellToolbarOverflowMenuOpen"
                    v-model:equalize-page-widths="equalizePageWidths"
                    :document-info="shellToolbarSnapshot"
                    :compact-app-commands="compactAppCommands"
                    @open-annotate="activeWorkspace?.openCompactAnnotationTools?.()"
                    :has-pdf="shellToolbarHasPdf"
                    :scan-cleanup-running="shellScanCleanupTrigger.running"
                    :scan-cleanup-label="shellScanCleanupTrigger.label"
                    :can-use-assistant="assistantToggleShown"
                    :assistant-available="assistantPanelAvailable"
                    :assistant-open="assistantPanelOpen"
                    :assistant-label="t('assistant.toggle')"
                    :document-busy="shellToolbarDocumentBusy"
                    :surface="readerToolbarSurface"
                    :is-fullscreen="isFullscreen"
                    :fullscreen-supported="fullscreenSupported"
                    v-on="windowMenuListeners"
                    @open-file="handleFallbackToolbarOpenFile"
                    @toggle-assistant="assistantPanel.toggle()"
                    @open-settings="openSettingsPage"
                    @combine-files="openCombinePage"
                    @toggle-fullscreen="handleToggleFullscreen"
                />
            </div>
        </div>

        <div
            class="workspace-main-shell"
            :style="{ '--app-menubar-width': wideMenus ? `${menubarWidth}px` : undefined }"
        >
            <EditorPanesHost
                :layout="layout"
                :panes="panes"
                :tabs="tabs"
                :active-pane-id="isShellActive ? activePaneId : null"
                :is-shell-active="isShellActive"
                :is-tab-transition-busy="isTabTransitionBusy"
                :tab-context-availability-by-pane="tabContextAvailabilityByPane"
                :start-presentation-by-tab-id="startPresentationByTabId"
                :start-busy-tab-ids="startBusyTabIds"
                :assistant-busy-tab-ids="assistantTabStore.assistantBusyTabIds.value"
                :tab-lifecycle-by-id="tabLifecycleById"
                :document-sessions-by-tab-id="documentSessionsByTabId"
                :zen-mode="isFullscreen"
                :zen-active-tab-id="activeTabId"
                :maximized-pane-id="maximizedPaneId"
                :is-workspace-layout-resizing="isWorkspaceLayoutResizing"
                @activate-pane="activatePane"
                @activate-tab="activateTab"
                @close-tab="handleCloseTab"
                @new-tab="createTabInPane"
                @reorder-tab="moveTabWithinPane"
                @tab-context-command="handleTabContextCommand"
                @update-tab-start-section="setTabStartSection"
                @save-tab-settings-presentation="saveTabSettingsPresentation"
                @update-tab-start-busy="setTabStartBusy"
                @open-in-new-tab="handleOpenInNewTab"
                @request-close-tab="handleCloseTab"
                @update-split-ratio="setSplitRatio"
                @update-layout-resizing="isEditorDividerResizing = $event"
            />
            <AgentAssistantPanel
                class="workspace-assistant"
                v-if="assistantPanelEnabled && assistantPanelOpen && !isFullscreen"
                :active-tab-id="activeTabId"
                :chat-scope="assistantChatScope"
                :is-chat-scope-pending="assistantChatScopePending"
                :active-document-name="assistantActiveDocumentName"
                :width="assistantPanelWidth"
                :is-resizing="isAssistantPanelResizing"
                @resize-start="startAssistantPanelResize"
                @close="assistantPanel.close()"
            />
        </div>

        <!-- The window, not the active document, owns update progress, so it
             stays in place across tabs. -->
        <CompactBottomLane :inert-overlay="isCompactSidebarOverlay" />
        <div class="editor-global-status-row">
            <div
                id="editor-global-status-host"
                class="editor-global-status-host"
            />
            <div
                v-if="showBrowserInstallHint"
                class="browser-install-hint"
            >
                <AppIcon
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
                    <span>{{ t('webApp.installDesktop') }}</span>
                    <AppIcon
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
                    <AppIcon
                        name="i-ph-x"
                        class="browser-install-dismiss-icon"
                    />
                </button>
            </div>
            <AppUpdateStatusItem
                v-if="isUpdateSupported"
                :status="updatesStatus"
                @check="checkForUpdates"
                @download="updatesDialogBindings.handleDownloadUpdate"
                @open-ready="showUpdateDialog"
            />
        </div>
        <ManagedLibraryDialog
            v-if="libraryOpen && managedDocuments"
            :documents="managedDocuments"
            @close="libraryOpen = false"
        />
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
            :title="updatesDialogBindings.updatesDialogTitle.value"
            :description="updatesDialogBindings.updatesDialogDescription.value"
            :available="updatesDialog.kind === 'available'"
            :web-update="updatesStatus.androidPayload === 'web'"
            :ready="updatesDialog.kind === 'ready'"
            @update:open="handleUpdatesDialogOpenUpdate"
            @defer="updatesDialogBindings.handleDeferUpdate"
            @download="updatesDialogBindings.handleDownloadUpdate"
            @skip="updatesDialogBindings.handleSkipUpdate"
            @install="updatesDialogBindings.handleInstallUpdate"
        />
    </div>
</template>

<script lang="ts">
import { defineAsyncComponent } from 'vue';

// User-initiated surfaces load on first open; split policy: warmupDesktopViewerChunks.ts.
const ManagedLibraryDialog = defineAsyncComponent(() => import('@app/modules/workspace-shell/components/ManagedLibraryDialog.vue'));
const AgentAssistantPanel = defineAsyncComponent(() =>
    import('@app/modules/agent-panel/public/component-exports/agentAssistantPanel').then((module) => module.AgentAssistantPanel),
);
</script>

<script setup lang="ts">
import { useCompactViewport } from '@app/composables/useCompactViewport';
import { useFailureToast } from '@app/composables/useFailureToast';
import { usePenTabletMode } from '@app/composables/usePenTabletMode';
import { useMaximizedPane } from '@app/modules/workspace-shell/composables/useMaximizedPane';
import { useNewWhiteboard } from '@app/modules/workspace-shell/composables/useNewWhiteboard';
import { newWhiteboardCommandKey } from '@app/composables/useWhiteboardCommands';
import type { TPaneDirection } from '@contracts/editorPanes';
import { onDocumentNotice, onPdfSaved, type TDocumentNotice } from '@app/utils/managedDocuments';
import { assertNever } from '@contracts/assertNever';
import { provideManagedLibrary } from '@app/composables/useManagedLibrary';
import { provideBackStack } from '@app/composables/androidBackStack';
import { rememberReadingView } from '@app/modules/workspace-shell/document-sessions/recentReadingView';
import { useElementSize, useEventListener, useMediaQuery, useMounted } from '@vueuse/core';
import WindowMenuButton from './WindowMenuButton.vue';
import { useUiScale } from '@app/composables/useUiScale';
import { guardAsync } from '@app/utils/asyncGuard';
import { createDisposalFlag } from '@app/utils/createDisposalFlag';
import { resolveAppWindowTitle } from '@app/utils/appWindowTitle';
import { traceRendererStartup } from '@app/utils/traceRendererStartup';
import { syncBrowserWindowTitle } from '@app/platform/browserWindowTabs';
import { setBrowserExtensionAutoHandBackGuard } from '@app/platform/browserExtensionLaunch';
import AppUpdateStatusItem from '@app/modules/workspace-shell/components/AppUpdateStatusItem.vue';
import AppUpdatesDialog from '@app/modules/workspace-shell/components/AppUpdatesDialog.vue';
import DirtyTabCloseDialog from '@app/modules/workspace-shell/components/DirtyTabCloseDialog.vue';
import DocumentPasswordDialog from '@app/modules/workspace-shell/components/DocumentPasswordDialog.vue';
import UnencryptedSaveDialog from '@app/modules/workspace-shell/components/UnencryptedSaveDialog.vue';
import EditorPanesHost from '@app/modules/workspace-shell/components/EditorPanesHost.vue';
import CompactBottomLane from '@app/modules/workspace-shell/components/CompactBottomLane.vue';
import PdfDocumentIdentity from '@app/modules/workspace-shell/components/PdfDocumentIdentity.vue';
import WorkspacePdfToolbarView from '@app/modules/workspace-shell/components/WorkspacePdfToolbarView.vue';
import ToolbarAppMenu from '@app/components/toolbar/ToolbarAppMenu.vue';
import ToolbarOverflowMenu from '@app/components/toolbar/ToolbarOverflowMenu.vue';
import { useReaderToolbarSurface } from '@app/composables/useReaderToolbarSurface';
import { paneActionKey, useAppShellDirectionalTabs } from '@app/modules/workspace-shell/composables/useAppShellDirectionalTabs';
import { useAppShellLifecycle } from '@app/modules/workspace-shell/composables/useAppShellLifecycle';
import { useAppShellTabLifecycle } from '@app/modules/workspace-shell/composables/useAppShellTabLifecycle';
import { createWorkspaceLayoutChange } from '@app/modules/workspace-shell/composables/workspaceLayoutChange';
import { useAppShellUpdatesDialog } from '@app/modules/workspace-shell/composables/useAppShellUpdatesDialog';
import { useAppShellWorkspaceRouting } from '@app/modules/workspace-shell/composables/useAppShellWorkspaceRouting';
import { useExternalFileDrop } from '@app/modules/workspace-shell/composables/useExternalFileDrop';
import { useDirtyTabCloseDialog } from '@app/modules/workspace-shell/composables/useDirtyTabCloseDialog';
import { useNativeWindowCloseHandshake } from '@app/modules/workspace-shell/composables/useNativeWindowCloseHandshake';
import { useShellWorkspaceToolbar } from '@app/modules/workspace-shell/composables/useShellWorkspaceToolbar';
import { useMenuSync } from '@app/modules/workspace-shell/composables/useMenuSync';
import { useWorkspaceShellState } from '@app/modules/workspace-shell/composables/useWorkspaceShellState';
import { useWorkspaceDocumentSessions } from '@app/modules/workspace-shell/document-sessions/useWorkspaceDocumentSessions';
import { documentViewDetachKey } from '@app/modules/workspace-shell/documentViewContext';
import { provideDocumentContextRegistry } from '@app/modules/workspace-shell/documentContext';
import { describeTabDocument, snapshotOccupiesTab } from '@app/modules/workspace-shell/document-sessions/workspaceDocumentController';
import { useTabsShellBindings } from '@app/modules/workspace-shell/composables/useTabsShellBindings';
import { useAgentWorkspaceSnapshot } from '@app/modules/workspace-shell/composables/useAgentWorkspaceSnapshot';
import { useAssistantPanelResize } from '@app/modules/workspace-shell/composables/useAssistantPanelResize';
import { useAssistantChatScope } from '@app/modules/workspace-shell/composables/useAssistantChatScope';
import type { IBrowserMenuCommandItem } from '@app/composables/useBrowserMenuItems';
import { provideAppUpdates } from '@app/composables/useAppUpdates';
import { provideAssistantPanel } from '@app/composables/useAssistantPanel';
import { provideAssistantTabStore } from '@app/composables/useAssistantTabStore';
import { useRuntimeEnvironment } from '@app/composables/useRuntimeEnvironment';
import { useEditorPanesManager } from '@app/modules/workspace-shell/composables/useEditorPanesManager';
import { useWorkspaceRestoreTracker } from '@app/modules/workspace-shell/composables/useWorkspaceRestoreTracker';
import { installAppShellE2EHooks } from '@app/modules/workspace-shell/automation/installAppShellE2EHooks';
import { isAutomationSession } from '@app/utils/isAutomationSession';
import { hasNoShortcutModifiers } from '@app/utils/shortcutKey';
import { useAppShellResilience } from '@app/modules/workspace-shell/composables/useAppShellResilience';
import { useWorkspaceMemoryPressureMonitor } from '@app/modules/workspace-shell/composables/useWorkspaceMemoryPressureMonitor';
import { useUnencryptedSaveNotice } from '@app/modules/workspace-shell/composables/useUnencryptedSaveNotice';
import { useAppShellToolPages } from '@app/modules/workspace-shell/composables/useAppShellToolPages';
import { useWindowTabTransfers } from '@app/modules/workspace-shell/composables/useWindowTabTransfers';
import { useBrowserInstallHint } from '@app/modules/workspace-shell/composables/useBrowserInstallHint';
import { useBrowserDirtyUnloadGuard } from '@app/modules/workspace-shell/composables/useShutdownSaveFlushReporting';
import { useDirectOpenAutomationDispatcherShell } from '@app/modules/workspace-shell/automation/directOpenAutomationDispatcher';
import {
    describeScanCleanupTrigger,
    flushScanCleanupDocumentPreferencesStore,
    flushScanCleanupPreferencesStore,
} from '@app/modules/scan-cleanup/public/runtime';
import { resolveTabLifecycleStates } from '@app/modules/workspace-shell/tabs/resolveTabLifecycleStates';
import { useScanCleanupRunCoordinator } from '@app/modules/workspace-shell/composables/useScanCleanupRunCoordinator';
import { pruneStartPresentationByTabId } from '@app/modules/workspace-shell/tabs/pruneStartPresentationByTabId';
import type { ISettingsPresentation, IStartPresentation, TStartSection } from '@app/types/startSection';
import type { ICompactTabGroup, ITab } from '@app/types/tabs';
import { useDocumentVisibility } from '@vueuse/core';
import { isElectronRoutePath, usesSystemUpdateInstaller } from '@app/utils/platform';
import { resolveTabRow, startTabLabelKey } from '@app/modules/workspace-shell/composables/useTabRows';
import { hasRunningDocumentActivity } from '@app/modules/workspace-shell/documentActivity';
import type { IHostZenModeState } from '@contracts/hostPlatformFeature';
import { getHostCapability } from '@app/utils/getHostCapability';
import { getDocumentWindowCapability } from '@app/utils/platformDocuments';
traceRendererStartup('index.vue script setup start');
useDirectOpenAutomationDispatcherShell();
const editorPanesManager = useEditorPanesManager({
    isTabEmpty: (tabId) => isTabEmpty(tabId) && !startBusyTabIds.value.has(tabId),
});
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
    activateTab,
    createTab,
    closeTab,
    moveTabWithinPane,
    splitPane,
    closePane,
    setSplitRatio,
    moveTabToPane,
} = editorPanesManager;
ensureAtLeastOneTab();
const { maximizedPaneId, canMaximizePane, toggleMaximizedPane } = useMaximizedPane({ panes, activePaneId });
const penTabletMode = usePenTabletMode();
const { t } = useTypedI18n();
const { presentNoticeToast } = useFailureToast();
onScopeDispose(
    onPdfSaved(({ name, location, updated }) => {
        libraryOpen.value = false;
        if (location === 'downloads') {
            presentNoticeToast({
                tone: 'success',
                title: t('localPdf.savedInDownloads'),
                ...(name ? { description: name } : {}),
                duration: 6000,
            });
            return;
        }
        presentNoticeToast({
            tone: 'success',
            title: name ? t('localPdf.savedCopy', { name }) : t('localPdf.savedUnnamed'),
            duration: updated ? 4000 : 6000,
        });
    }),
);
function presentDocumentNotice(notice: TDocumentNotice) {
    switch (notice.kind) {
        case 'unsupported': {
            const { openSupported } = notice;
            presentNoticeToast({
                tone: 'warning',
                title: t('externalDocuments.unsupportedTitle', { names: notice.names.join(', ') }),
                description: t('externalDocuments.unsupportedDescription'),
                duration: Number.POSITIVE_INFINITY,
                progress: false,
                ...(openSupported
                    ? {
                          actions: [
                              {
                                  label: t('externalDocuments.openSupported', { count: notice.supportedCount }),
                                  onClick: () => {
                                      void openSupported().catch(() => presentDocumentNotice({ kind: 'unreadable' }));
                                  },
                              },
                          ],
                      }
                    : {}),
            });
            return;
        }
        case 'unreadable':
            presentNoticeToast({ tone: 'warning', title: t('externalDocuments.unreadable') });
            return;
        case 'pick-interrupted':
            presentNoticeToast({
                tone: 'warning',
                title: t('externalDocuments.pickInterruptedTitle'),
                description: t('externalDocuments.pickInterruptedDescription'),
                duration: Number.POSITIVE_INFINITY,
                progress: false,
            });
            return;
        case 'save-interrupted': {
            const { retry } = notice;
            presentNoticeToast({
                tone: 'warning',
                title: t('externalDocuments.saveInterruptedTitle'),
                description: t('externalDocuments.saveInterruptedDescription', { name: notice.name }),
                duration: Number.POSITIVE_INFINITY,
                progress: false,
                ...(retry
                    ? {
                          actions: [
                              {
                                  label: t('common.retry'),
                                  onClick: () => {
                                      void retry().catch(() =>
                                          presentNoticeToast({ tone: 'warning', title: t('externalDocuments.retryFailed') }),
                                      );
                                  },
                              },
                          ],
                      }
                    : {}),
            });
            return;
        }
        case 'result-unsaved': {
            const { retry, discard } = notice;
            presentNoticeToast({
                tone: 'warning',
                title: t('externalDocuments.resultUnsavedTitle'),
                description: t('externalDocuments.resultUnsavedDescription'),
                duration: Number.POSITIVE_INFINITY,
                progress: false,
                actions: [
                    { label: t('common.retry'), onClick: retry },
                    { label: t('externalDocuments.discardResult'), onClick: () => void discard() },
                ],
            });
            return;
        }
        default:
            assertNever(notice);
    }
}
// A notice from Android can arrive while EVB is returning from the share sheet or a picker,
// before the WebView paints again. A toast mounted then measures and animates off screen,
// so present queued notices only once the page renders frames.
const documentVisibility = useDocumentVisibility();
const queuedNotices: TDocumentNotice[] = [];
let noticeFrame = 0;
function flushNotices() {
    if (documentVisibility.value !== 'visible' || noticeFrame || !queuedNotices.length) {
        return;
    }
    noticeFrame = requestAnimationFrame(() => {
        noticeFrame = requestAnimationFrame(() => {
            noticeFrame = 0;
            for (const notice of queuedNotices.splice(0)) {
                presentDocumentNotice(notice);
            }
        });
    });
}
watch(documentVisibility, flushNotices);
onScopeDispose(
    onDocumentNotice((notice) => {
        queuedNotices.push(notice);
        flushNotices();
    }),
);
onScopeDispose(() => cancelAnimationFrame(noticeFrame));
const { settings: appSettings, save: saveAppSettings, updateSetting } = useSettings();

const equalizePageWidths = computed({
    get: () => appSettings.value.equalizePageWidths,
    set: (value: boolean) => updateSetting('equalizePageWidths', value),
});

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
const { unencryptedSaveNoticeOpen, unencryptedSaveNoticeDontShowAgain, confirmUnencryptedSaveNotice, cancelUnencryptedSaveNotice } =
    useUnencryptedSaveNotice();

function handleUnencryptedSaveNoticeOpenUpdate(open: boolean) {
    if (!open) {
        cancelUnencryptedSaveNotice();
    }
}

function handleUnencryptedSaveNoticeDontShowAgainUpdate(value: boolean) {
    unencryptedSaveNoticeDontShowAgain.value = value;
}
const isShellActive = ref(true);
onActivated(() => {
    isShellActive.value = true;
});
onDeactivated(() => {
    isShellActive.value = false;
});
const startPresentationByTabId = ref<Record<string, IStartPresentation>>({});
// Start tabs running a combine: unmounting one would cancel the run.
const startBusyTabIds = shallowRef<ReadonlySet<string>>(new Set());
const isStartupOpenClaimPending = ref(true);
const { isBrowserRuntime, isDesktopRuntime } = useRuntimeEnvironment();
const { browserInstallUrl, dismissBrowserInstallHint, handleBrowserInstallHintClick, showBrowserInstallHint } = useBrowserInstallHint({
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
const tabActivationOrder = shallowRef<string[]>([]);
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
            startPresentationByTabId.value = pruneStartPresentationByTabId(startPresentationByTabId.value, nextTabs);
            if ([...startBusyTabIds.value].some((tabId) => !tabIds.has(tabId))) {
                startBusyTabIds.value = new Set([...startBusyTabIds.value].filter((tabId) => tabIds.has(tabId)));
            }
        }
        if (nextOrder !== tabActivationOrder.value) {
            tabActivationOrder.value = nextOrder;
        }
    },
    { immediate: true },
);
const assistantPanelEnabled = computed(() => isDesktopRuntime.value && appSettings.value.assistantPanelEnabled);
const assistantTabStore = provideAssistantTabStore({
    isEnabled: assistantPanelEnabled,
});
const tabLifecycleById = computed(() => {
    const documentTabIds = new Set<string>();
    const dirtyTabIds = new Set<string>();
    const openingTabIds = new Set<string>();
    const viewHeldTabIds = new Set<string>();
    for (const [tabId, session] of Object.entries(documentSessionsByTabId.value)) {
        const snapshot = session.snapshot.value;
        if (snapshotOccupiesTab(snapshot)) {
            documentTabIds.add(tabId);
        }
        if (snapshot.dirty) {
            dirtyTabIds.add(tabId);
        }
        if (snapshot.activeTransaction !== null && snapshot.activeTransaction.kind !== 'close') {
            openingTabIds.add(tabId);
        }
        if (session.getView(tabId)?.isMountHeld.value === true) {
            viewHeldTabIds.add(tabId);
        }
    }
    return Object.fromEntries(
        resolveTabLifecycleStates({
            activationOrder: tabActivationOrder.value,
            panes: panes.value,
            stagedTabIds: stagedTabIds.value,
            policy: appSettings.value.tabMemoryPolicy,
            tabs: tabs.value,
            documentTabIds,
            dirtyTabIds,
            openingTabIds,
            startBusyTabIds: startBusyTabIds.value,
            assistantBusyTabIds: assistantTabStore.assistantBusyTabIds.value,
            viewHeldTabIds,
            tier: workspaceMemoryBudget.value.deviceTier,
            targetWarmViewers: workspaceMemoryBudget.value.targetWarmViewers,
        }).map((state) => [state.tabId, state]),
    );
});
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
    isUpdateSupported,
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
} = useDirtyTabCloseDialog({ getSession: getDocumentSession });
const changeWorkspaceLayout = createWorkspaceLayoutChange({
    setWorkspaceLayoutResizing: (value) => {
        isEditorLayoutChanging.value = value;
    },
    documentSessionsByTabId,
});
const documentContexts = provideDocumentContextRegistry();
useNativeWindowCloseHandshake({
    documentSessionsByTabId,
    documentContexts,
    flushSettings: flushDesktopSettings,
    requestDirtyCloseConfirmation: requestDirtyWindowCloseConfirmation,
});
useBrowserDirtyUnloadGuard(
    () => isBrowserRuntime.value && Object.values(documentSessionsByTabId.value).some((session) => session.snapshot.value.dirty),
);
const cleanupExtensionAutoHandBackGuard = setBrowserExtensionAutoHandBackGuard(
    () => tabs.value.length <= 1 && !Object.values(documentSessionsByTabId.value).some((session) => session.snapshot.value.dirty),
);
const activeTabDocument = computed(() => {
    const session = activeDocumentSession.value;
    return session ? describeTabDocument(session.snapshot.value) : null;
});
const {
    hasActiveDocument: assistantHasActiveDocument,
    activeDocumentName: assistantActiveDocumentName,
    chatScopePending: assistantChatScopePending,
    chatScope: assistantChatScope,
} = useAssistantChatScope({
    activeTabId,
    activeDocumentSession,
    activeTabDocument,
    isTabEmpty,
});
const assistantPanel = provideAssistantPanel({
    isEnabled: computed(() => assistantPanelEnabled.value && !isFullscreen.value),
    hasActiveDocument: assistantHasActiveDocument,
    activeTabId,
});
const { isAvailable: assistantPanelAvailable, isEnabled: assistantToggleShown, isOpen: assistantPanelOpen } = assistantPanel;
watch(assistantPanelEnabled, (enabled) => {
    if (!enabled) {
        assistantPanel.closeAll();
    }
});
watch(
    () =>
        tabs.value.map((tab) => ({
            id: tab.id,
            empty: isTabEmpty(tab.id),
            phase: documentSessionsByTabId.value[tab.id]?.snapshot.value.phase ?? null,
            documentInstanceId: documentSessionsByTabId.value[tab.id]?.snapshot.value.identity.documentInstanceId ?? null,
        })),
    (nextTabs, previousTabs) => {
        if (!previousTabs) {
            return;
        }
        const nextById = new Map(nextTabs.map((tab) => [tab.id, tab]));
        for (const previous of previousTabs) {
            const current = nextById.get(previous.id);
            const removed = !current;
            const closedToStart = Boolean(
                current && !previous.empty && current.empty && current.phase !== 'opening' && current.phase !== 'closing',
            );
            const documentReplaced = Boolean(
                current &&
                previous.documentInstanceId !== null &&
                current.documentInstanceId !== null &&
                previous.documentInstanceId !== current.documentInstanceId,
            );
            if (removed || closedToStart) {
                assistantPanel.closeTab(previous.id);
                assistantTabStore.disposeTab(previous.id);
            } else if (documentReplaced) {
                assistantTabStore.disposeTab(previous.id);
            }
        }
    },
);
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
    documentContexts,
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
    { capture: true },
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
    shellToolbarDocumentBusy,
    shellToolbarMutationLocked,
    shellToolbarHasPdf,
    shellToolbarOcrWorkingCopyPath,
    shellToolbarOverflowMenuOpen,
    shellToolbarSnapshot,
    readerToolbarListeners,
    readerToolbarState,
    showShellMenus,
    windowMenuListeners,
} = useShellWorkspaceToolbar({
    activeDocumentSession,
    activeDocumentView,
    isToolbarHidden: () => !isShellActive.value || isFullscreen.value,
});
const { managedDocuments, libraryOpen } = provideManagedLibrary();
const backStack = provideBackStack(() => isShellActive.value);
backStack.register(isFullscreen, () => setZenMode(false));
backStack.register(shellToolbarAppMenuOpen, () => {
    shellToolbarAppMenuOpen.value = false;
});
backStack.register(shellToolbarOverflowMenuOpen, () => {
    shellToolbarOverflowMenuOpen.value = false;
});
backStack.register(dirtyTabCloseDialogOpen, () => handleDirtyTabCloseDialogOpenUpdate(false));
backStack.register(unencryptedSaveNoticeOpen, cancelUnencryptedSaveNotice);
backStack.register(updatesDialogOpen, closeUpdatesDialog);

const readerToolbarSurface = useReaderToolbarSurface(isDesktopRuntime);
const shellScanCleanupTrigger = computed(() =>
    describeScanCleanupTrigger(shellToolbarOcrWorkingCopyPath.value, shellToolbarSnapshot.value.totalPages, t),
);

const updatesDialogBindings = useAppShellUpdatesDialog({
    updatesStatus,
    updatesDialog,
    checkForUpdates,
    updatesDialogVersion,
    closeUpdatesDialog,
    deferUpdate,
    downloadUpdate,
    skipUpdateVersion,
    installUpdateNow,
});

const { handleIncomingTabTransfer, moveTabToNewWindow, moveTabToWindow, mergeWindowInto } = useWindowTabTransfers({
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
    isTabStartBusy: (tabId) => startBusyTabIds.value.has(tabId),
    removeTabFromState,
    resolveTabForAction,
    handleCloseTab,
    moveTabToNewWindow,
    moveTabToWindow,
    mergeWindowInto,
});
function setTabStartSection(tabId: string, section: TStartSection) {
    startPresentationByTabId.value[tabId] = { ...startPresentationByTabId.value[tabId], section };
}

function saveTabSettingsPresentation(tabId: string, settings: ISettingsPresentation) {
    const presentation = startPresentationByTabId.value[tabId];
    if (presentation) {
        presentation.settings = settings;
    }
}

function setTabStartBusy(tabId: string, busy: boolean) {
    const next = new Set(startBusyTabIds.value);
    if (busy) {
        next.add(tabId);
    } else {
        next.delete(tabId);
    }
    startBusyTabIds.value = next;
}

function isTabEmpty(tabId: string) {
    const session = getDocumentSession(tabId);
    return !session || !snapshotOccupiesTab(session.snapshot.value);
}

function findEmptyTab(isReusable: (tab: ITab) => boolean) {
    return (
        [getTabById(activeTabId.value), ...tabs.value].find(
            (tab) => tab && !workspaceRestoreTracker.has(tab.id) && isTabEmpty(tab.id) && isReusable(tab),
        ) ?? null
    );
}
const { hasOpenModal } = useOpenModalState();
watch(
    isFullscreen,
    (zenMode) => {
        if (typeof document !== 'undefined') {
            document.documentElement.toggleAttribute('data-shell-statusbar', !zenMode);
        }
    },
    { immediate: true, flush: 'sync' },
);
onScopeDispose(() => {
    if (typeof document !== 'undefined') {
        document.documentElement.removeAttribute('data-shell-statusbar');
    }
});
const hideImmersiveToolbar = computed(
    () =>
        shellToolbarSnapshot.value.immersiveChromeHidden &&
        !shellToolbarAppMenuOpen.value &&
        !shellToolbarOverflowMenuOpen.value &&
        !hasOpenModal.value &&
        !shellToolbarSnapshot.value.showSidebar &&
        !shellToolbarSnapshot.value.compactSearchOpen,
);
const route = useRoute();
const isBrowserShellRoute = computed(() => !isElectronRoutePath(route.path));
const { isCompactViewport } = useCompactViewport();
// Phone chrome scales its icons with Android's system text size.
useTextZoom();
// On a phone, Settings and Combine are pages with their own Back header, which
// stands in for the window's top bar instead of stacking under it.
const compactToolPageActive = computed(
    () =>
        isCompactViewport.value &&
        !shellToolbarHasPdf.value &&
        activeTabId.value !== null &&
        (startPresentationByTabId.value[activeTabId.value]?.section ?? 'recent') !== 'recent',
);
const shellMenusShown = computed(() => showShellMenus.value && !compactToolPageActive.value);
const menubarHost = useTemplateRef<HTMLElement>('menubarHost');
const { width: menubarWidth } = useElementSize(menubarHost);
const { effectiveScale, hostSnapshot, integratedTitleBar } = useUiScale();

const hasMenuSpace = useMediaQuery(() => `(min-width: ${56 * effectiveScale.value}rem) and (pointer: fine)`);
const mounted = useMounted();
const wideMenus = computed(
    () =>
        mounted.value &&
        isBrowserShellRoute.value &&
        shellMenusShown.value &&
        panes.value.length === 1 &&
        !assistantPanelOpen.value &&
        !isFullscreen.value &&
        !isCompactViewport.value &&
        hasMenuSpace.value,
);
const isCompactSidebarOverlay = computed(
    () =>
        isShellActive.value &&
        isCompactViewport.value &&
        showShellMenus.value &&
        activeWorkspace.value !== null &&
        shellToolbarSnapshot.value.sidebarVisible,
);

const compactTabGroups = computed<ICompactTabGroup[]>(() =>
    panes.value.map((pane) => ({
        id: pane.paneId,
        rows: pane.tabIds.flatMap((id) => {
            const session = documentSessionsByTabId.value[id];
            if (!session) {
                return [];
            }
            return [
                resolveTabRow(
                    {
                        id,
                        ...describeTabDocument(session.snapshot.value),
                        isBusy:
                            hasRunningDocumentActivity(documentContexts.get(session)?.documentActivity.value ?? []) ||
                            assistantTabStore.assistantBusyTabIds.value.has(id),
                    },
                    pane.paneId === activePaneId.value ? pane.activeTabId : null,
                    t(startTabLabelKey(startPresentationByTabId.value[id]?.section)),
                ),
            ];
        }),
    })),
);

function activateTabById(tabId: string) {
    const pane = getPaneByTabId(tabId);
    if (!pane) {
        return;
    }

    activateTab(pane.paneId, tabId);
}

const { recentFiles, isResolved: recentFilesResolved, loadRecentFiles, clearRecentFiles } = useRecentFiles();

useAgentWorkspaceSnapshot({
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

const { persistCheckpointNow } = useAppShellResilience(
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

const { openCombinePage, openSettingsPage } = useAppShellToolPages({
    activePaneId,
    activateTabById,
    createTab,
    findEmptyTab,
    getTabStartSection: (tabId) => startPresentationByTabId.value[tabId]?.section ?? 'recent',
    setTabStartSection,
});

// Opening Updates is navigation, never a check, download or installation.
// Reuse the Settings tab and its update owner, including an existing transfer.
function openUpdatesPage() {
    const tabId = openSettingsPage();
    saveTabSettingsPresentation(tabId, {
        openDisclosures: startPresentationByTabId.value[tabId]?.settings?.openDisclosures ?? [],
        scrollTop: 0,
        focusUpdates: true,
    });
}

useEventListener('evb-open-updates', openUpdatesPage);

const compactAppCommands = computed<IBrowserMenuCommandItem[]>(() => {
    const commands: IBrowserMenuCommandItem[] = [{ label: t('toolbar.settings'), icon: 'i-ph-gear', onSelect: openSettingsPage }];
    if (usesSystemUpdateInstaller() && isUpdateSupported.value) {
        commands.push({
            label: t('settings.updates'),
            searchText: t('settings.checkForUpdates'),
            icon: 'i-ph-arrows-clockwise',
            onSelect: openUpdatesPage,
        });
    }
    return commands;
});

const {
    tabContextAvailabilityByPane,
    splitEditorEmpty,
    handleTabContextCommand,
    performPaneAction,
    cleanup: cleanupDirectionalTabs,
} = useAppShellDirectionalTabs({
    handleOpenInNewTab,
    toggleMaximizedPane,
    stagedTabIds,
    activePaneId,
    panes,
    tabs,
    documentSessionsByTabId,
    isTabTransitionBusy,
    getPaneById,
    getPaneByTabId,
    splitPane,
    moveTabToPane,
    createTab,
    activatePane,
    activateTab,
    linkDocumentView: documentSessions.linkView,
    isSingletonPlaceholderCloseBlocked,
    isTabStartBusy: (tabId) => startBusyTabIds.value.has(tabId),
    enqueueTabTransition,
    changeWorkspaceLayout,
    moveTabToNewWindow,
    moveTabToWindow,
    handleCloseTab,
});

provide(paneActionKey, performPaneAction);

useMenuSync({
    activeDocumentView,
    activePaneId,
    assistantPanelEnabled,
    shellState,
    tabContextAvailabilityByPane,
    canMaximizePane,
    isPaneMaximized: computed(() => maximizedPaneId.value !== null),
    penTabletMode: penTabletMode.enabled,
});

const { cleanup: cleanupExternalFileDrop } = useExternalFileDrop({
    openPathsInAppropriateTab,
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

        guardAsync(getDocumentWindowCapability().setWindowTitle(nextTitle), {
            category: 'background-diagnostic',
            scope: 'window-title',
            message: 'Failed to sync window title',
        });
    },
    { immediate: true },
);

function canOpenNewPane(direction: TPaneDirection) {
    return activePaneId.value !== null && tabContextAvailabilityByPane.value[activePaneId.value]?.splitEmpty[direction] === true;
}
const { openNewWhiteboard } = useNewWhiteboard({
    hasActiveDocument: computed(() => activeTabId.value !== null && !isTabEmpty(activeTabId.value)),
    canOpenNewPane,
    openNewPane: splitEditorEmpty,
    openPathInAppropriateTab,
});
provide(newWhiteboardCommandKey, openNewWhiteboard);

useTabsShellBindings({
    isActive: isShellActive,
    tabs: selectableTabs,
    workspaceRefs,
    activeTabId,
    activeWorkspace,
    createTab: () => createTab({ activate: true }),
    activateTab: activateTabById,
    isTabShown: (tabId) => (!isFullscreen.value || activeTabId.value === tabId) && getPaneByTabId(tabId)?.activeTabId === tabId,
    handleCloseTab: async (tabId) => {
        const pane = getPaneByTabId(tabId);
        if (pane) {
            await handleCloseTab(pane.paneId, tabId);
        }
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
    canOpenNewPane,
    handleWindowTabsAction,
    toggleAssistant: () => assistantPanel.toggle(),
    toggleMaximizedPane,
    togglePenTabletMode: penTabletMode.toggle,
    openNewWhiteboard,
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
    ensureUpdatesInitialized,
    handleIncomingTabTransfer,
    cleanupDirectionalTabs,
    cleanupExternalFileDrop,
});
</script>
<style scoped src="./AppShellRoot.css"></style>
