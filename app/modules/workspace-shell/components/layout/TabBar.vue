<template>
    <div
        ref="tabBarRef"
        class="tab-bar"
        :class="{
            'is-split-pane': panePresentation !== 'single',
            'is-split-active-pane': panePresentation === 'split-active',
        }"
        :data-pane-presentation="panePresentation"
    >
        <div
            class="tab-strip"
            data-tab-list
        >
            <div
                class="tab-list"
                role="tablist"
                aria-orientation="horizontal"
                :aria-label="t('tabs.tabListLabel')"
            >
                <div
                    v-for="tab in tabRows"
                    :key="tab.id"
                    :data-tab-id="tab.id"
                    role="tab"
                    class="tab"
                    :class="{
                        'is-active': tab.isActive,
                        'is-dirty': tab.isDirty,
                        'is-busy': tab.isBusy,
                        'is-dragging': tab.isDragging,
                    }"
                    :aria-label="tab.title"
                    :aria-description="tab.ariaDescription"
                    :aria-selected="tab.isActive"
                    :aria-posinset="tab.posinset"
                    :aria-setsize="tab.setsize"
                    :tabindex="tab.tabindex"
                    @focusin="handleTabFocus(tab.id)"
                    @click="handleTabClick(tab.id)"
                    @auxclick.prevent="handleAuxClick($event, tab.id)"
                    @keydown="handleTabKeydown($event, tab.id)"
                    @pointerdown="onPointerDown($event, tab.index)"
                    @contextmenu.prevent.stop="openTabContextMenu($event, tab.id)"
                >
                    <AppTooltip
                        :text="tab.title"
                        :delay-duration="800"
                        usefulness="overflow"
                    >
                        <span class="tab-label">{{ tab.label }}</span>
                    </AppTooltip>
                    <button
                        type="button"
                        class="tab-close"
                        :class="{ 'is-visible': tab.isActive }"
                        :aria-label="t('tabs.closeTab')"
                        :disabled="!canCloseTabs"
                        :tabindex="tab.closeTabindex"
                        @pointerdown.stop
                        @click.stop="requestClose(tab.id)"
                        @keydown.enter.stop
                        @keydown.space.stop
                    >
                        <AppIcon
                            name="ph:x"
                            class="tab-action-icon"
                        />
                    </button>
                </div>
            </div>
            <button
                type="button"
                class="tab-new"
                :aria-label="t('tabs.newTab')"
                @click="handleNewTab"
            >
                <AppIcon
                    name="ph:plus"
                    class="tab-action-icon"
                />
            </button>
        </div>
    </div>

    <AppDropdownMenu
        v-model:open="contextMenu.visible"
        :items="contextMenuItems"
        :content="contextMenuContentOptions"
        content-class="tab-context-menu toolbar-menu-panel"
        portal="body"
    >
        <span
            class="tab-context-menu-anchor"
            :style="contextMenuAnchorStyle"
            aria-hidden="true"
        />
    </AppDropdownMenu>
</template>

<script setup lang="ts">
import { resolveTabRow, startTabLabelKey } from '@app/modules/workspace-shell/composables/useTabRows';
import { useFailureToast } from '@app/composables/useFailureToast';
import { captureFailureForPresentation } from '@app/utils/failureReporter';
import { BrowserLogger } from '@app/utils/browserLogger';
import type { TTabView } from '@app/types/tabs';
import { useTabDragReorder } from '@app/modules/workspace-shell/composables/useTabDragReorder';
import { hasFocusLeftMenu } from '@app/utils/menuFocus';
import type { TPaneDirection } from '@contracts/editorPanes';
import { isBrowserDocumentRef } from '@app/utils/documentRef';
import type { ITabContextAvailability, TDirectionalTabContextCommand, TTabContextCommand } from '@app/types/tabContextMenu';
import type { IWindowTabTargetWindow } from '@contracts/windowTabs';
import { canUseNativeWindowTabTransfers, getWindowTabsCapability } from '@app/utils/platformWindowTabs';
import { hasNoShortcutModifiers } from '@app/utils/shortcutKey';

const { t } = useTypedI18n();
const { presentFailureToast } = useFailureToast();
const SPLIT_DIRECTION_ORDER = ['right', 'down'] as const satisfies readonly TPaneDirection[];
type TDirectionalAvailabilityKind = 'split' | 'splitEmpty' | 'move';
type TStaticCommandKind = Exclude<TTabContextCommand['kind'], 'split' | 'split-empty'>;

interface IContextMenuAction {
    key: string;
    label: string;
    icon: string;
    command: TTabContextCommand;
}

interface IContextMenuSection {
    actions: IContextMenuAction[];
}

type TTabContextMenuItem =
    | { type: 'separator' }
    | {
          attributes: { 'data-tab-command': string };
          label: string;
          icon: string;
          onSelect: () => void;
      };

const {
    activeTabId,
    contextAvailability = undefined,
    panePresentation = 'single',
    tabs,
} = defineProps<{
    tabs: TTabView[];
    activeTabId: string | null;
    contextAvailability?: ITabContextAvailability | null;
    panePresentation?: 'single' | 'split-active' | 'split-inactive' | undefined;
}>();

const emit = defineEmits<{
    activate: [id: string];
    close: [id: string];
    'new-tab': [];
    reorder: [fromIndex: number, toIndex: number];
    'move-direction': [tabId: string, direction: 'left' | 'right', targetIndex?: number | null];
    'tab-context-command': [tabId: string, command: TTabContextCommand];
}>();

function handleNewTab() {
    emit('new-tab');
}

const tabBarRef = useTemplateRef<HTMLElement>('tabBarRef');
const focusedTabId = ref<string | null>(null);

watch(
    () => tabs.map((tab) => tab.id),
    (tabIds) => {
        if (focusedTabId.value !== null && !tabIds.includes(focusedTabId.value)) {
            focusedTabId.value = null;
            // A closed tab that held focus hands it to the tab that replaced
            // it, however late the close finished, instead of to the page.
            if (document.activeElement === document.body && activeTabId) {
                focusTab(activeTabId);
            }
        }
    },
    { flush: 'post' },
);
const contextMenu = ref<{
    visible: boolean;
    x: number;
    y: number;
    tabId: string | null;
}>({
    visible: false,
    x: 0,
    y: 0,
    tabId: null,
});
const windowTransferTargets = shallowRef<IWindowTabTargetWindow[]>([]);
const canUseNativeWindowTransfers = computed(() => canUseNativeWindowTabTransfers());
const contextMenuAnchorStyle = computed(() => ({
    left: `${contextMenu.value.x}px`,
    top: `${contextMenu.value.y}px`,
}));
const contextMenuContentOptions = {
    side: 'bottom' as const,
    align: 'start' as const,
    sideOffset: 0,
    collisionPadding: 8,
    positionStrategy: 'fixed' as const,
    updatePositionStrategy: 'always' as const,
    onCloseAutoFocus: returnFocusToTab,
};
const canCloseTabs = computed(() => contextAvailability?.canClose ?? true);
const clickedTab = computed(() => tabs.find((tab) => tab.id === contextMenu.value.tabId) ?? null);
const clickedTabIndex = computed(() => tabs.findIndex((tab) => tab.id === contextMenu.value.tabId));
const canCloseOthers = computed(() => canCloseTabs.value && tabs.length > 1);
const canCloseToRight = computed(() => canCloseTabs.value && clickedTabIndex.value >= 0 && clickedTabIndex.value < tabs.length - 1);
const clickedTabFilePath = computed(() => {
    const path = clickedTab.value?.originalPath ?? null;
    return typeof path === 'string' && path.trim().length > 0 && !isBrowserDocumentRef(path) ? path : null;
});
const canRevealClickedPath = computed(() => Boolean(clickedTabFilePath.value));

function isDirectionEnabled(kind: TDirectionalAvailabilityKind, direction: TPaneDirection) {
    return contextAvailability?.[kind][direction] ?? true;
}

function resolveDirectionalAvailabilityKind(command: TDirectionalTabContextCommand): TDirectionalAvailabilityKind {
    return command.kind === 'split-empty' ? 'splitEmpty' : command.kind;
}

function isDirectionalCommand(command: TTabContextCommand): command is TDirectionalTabContextCommand {
    return 'direction' in command;
}

function isDirectionalCommandEnabled(command: TDirectionalTabContextCommand) {
    return isDirectionEnabled(resolveDirectionalAvailabilityKind(command), command.direction);
}

function isStaticCommandEnabled(command: Exclude<TTabContextCommand, TDirectionalTabContextCommand>) {
    const staticAvailabilityByKind = {
        'new-tab': contextAvailability?.canCreate ?? true,
        'close-tab': contextAvailability?.canClose ?? true,
        'close-others': canCloseOthers.value,
        'close-right': canCloseToRight.value,
        'reveal-in-folder': canRevealClickedPath.value,
        'copy-path': canRevealClickedPath.value,
        'move-to-new-window': canUseNativeWindowTransfers.value && (contextAvailability?.canMoveToNewWindow ?? tabs.length > 1),
        'move-to-window': canUseNativeWindowTransfers.value && (contextAvailability?.canMoveToWindow ?? true),
    } satisfies Record<TStaticCommandKind, boolean>;

    return staticAvailabilityByKind[command.kind];
}

function isCommandEnabled(command: TTabContextCommand) {
    return isDirectionalCommand(command) ? isDirectionalCommandEnabled(command) : isStaticCommandEnabled(command);
}

function buildDirectionalActions(
    kind: 'split' | 'split-empty',
    labels: Record<TPaneDirection, string>,
    icons: Record<TPaneDirection, string>,
) {
    return SPLIT_DIRECTION_ORDER.flatMap((direction) => {
        const command: TTabContextCommand = {
            kind,
            direction,
        };
        if (!isCommandEnabled(command)) {
            return [];
        }

        return [
            {
                key: `${kind}-${direction}`,
                label: labels[direction],
                icon: icons[direction],
                command,
            } satisfies IContextMenuAction,
        ];
    });
}

const primaryActions = computed(() => {
    const actions: IContextMenuAction[] = [];
    if (isCommandEnabled({ kind: 'new-tab' })) {
        actions.push({
            key: 'new-tab',
            label: t('tabs.newTab'),
            icon: 'i-ph-plus',
            command: { kind: 'new-tab' },
        });
    }
    if (isCommandEnabled({ kind: 'close-tab' })) {
        actions.push({
            key: 'close-tab',
            label: t('tabs.closeTab'),
            icon: 'i-ph-x',
            command: { kind: 'close-tab' },
        });
    }
    if (isCommandEnabled({ kind: 'close-others' })) {
        actions.push({
            key: 'close-others',
            label: t('tabs.closeOthers'),
            icon: 'i-ph-x-circle',
            command: { kind: 'close-others' },
        });
    }
    if (isCommandEnabled({ kind: 'close-right' })) {
        actions.push({
            key: 'close-right',
            label: t('tabs.closeToRight'),
            icon: 'i-ph-arrow-line-right',
            command: { kind: 'close-right' },
        });
    }
    return actions;
});

const fileActions = computed(() => {
    const actions: IContextMenuAction[] = [];
    if (isCommandEnabled({ kind: 'reveal-in-folder' })) {
        actions.push({
            key: 'reveal-in-folder',
            label: t('status.showInFolder'),
            icon: 'i-ph-folder-open',
            command: { kind: 'reveal-in-folder' },
        });
    }
    if (isCommandEnabled({ kind: 'copy-path' })) {
        actions.push({
            key: 'copy-path',
            label: t('tabs.copyPath'),
            icon: 'i-ph-copy',
            command: { kind: 'copy-path' },
        });
    }
    return actions;
});

const windowActions = computed(() => {
    const actions: IContextMenuAction[] = [];
    if (isCommandEnabled({ kind: 'move-to-new-window' })) {
        actions.push({
            key: 'move-to-new-window',
            label: t('menu.moveTabToNewWindow'),
            icon: 'i-ph-arrow-square-out',
            command: { kind: 'move-to-new-window' },
        });
    }

    actions.push(
        ...windowTransferTargets.value.flatMap((targetWindow) => {
            const command = {
                kind: 'move-to-window',
                targetWindowId: targetWindow.windowId,
            } as const;
            if (!isCommandEnabled(command)) {
                return [];
            }

            return [
                {
                    key: `move-to-window-${targetWindow.windowId}`,
                    label: `${t('menu.moveTabToWindow')}: ${targetWindow.label}`,
                    icon: 'i-ph-arrow-square-out',
                    command,
                },
            ];
        }),
    );

    return actions;
});

const splitActions = computed(() =>
    buildDirectionalActions(
        'split',
        {
            right: t('menu.splitEditorRight'),
            left: t('menu.splitEditorLeft'),
            up: t('menu.splitEditorUp'),
            down: t('menu.splitEditorDown'),
        },
        {
            right: 'i-ph-square-split-horizontal',
            left: 'i-ph-square-split-horizontal',
            up: 'i-ph-square-split-vertical',
            down: 'i-ph-square-split-vertical',
        },
    ),
);

const menuSections = computed(() => {
    const sections: IContextMenuSection[] = [];
    if (primaryActions.value.length > 0) {
        sections.push({ actions: primaryActions.value });
    }
    if (splitActions.value.length > 0) {
        sections.push({ actions: splitActions.value });
    }
    if (fileActions.value.length > 0) {
        sections.push({ actions: fileActions.value });
    }
    if (windowActions.value.length > 0) {
        sections.push({ actions: windowActions.value });
    }
    return sections;
});

const contextMenuItems = computed(() => {
    const items: TTabContextMenuItem[] = [];
    for (const section of menuSections.value) {
        if (items.length > 0) {
            items.push({ type: 'separator' });
        }

        items.push(
            ...section.actions.map((action) => ({
                attributes: { 'data-tab-command': action.key },
                label: action.label,
                icon: action.icon,
                onSelect: () => runContextCommand(action.command),
            })),
        );
    }
    return items;
});

const { isDragging, dragIndex, onPointerDown, shouldSuppressClick } = useTabDragReorder(
    tabBarRef,
    (from, to) => emit('reorder', from, to),
    (index) => {
        const tab = tabs[index];
        if (tab) {
            emit('activate', tab.id);
        }
    },
    (index, direction, targetIndex) => {
        if (!isDirectionEnabled('move', direction)) {
            return;
        }
        const tab = tabs[index];
        if (tab) {
            emit('move-direction', tab.id, direction, targetIndex);
        }
    },
);

const tabRows = computed(() => {
    const tabStopId = focusedTabId.value ?? activeTabId;
    const total = tabs.length;
    const closable = canCloseTabs.value;
    const dragging = isDragging.value;
    const activeDragIndex = dragIndex.value;
    return tabs.map((tab, index) => {
        const row = resolveTabRow(tab, activeTabId, t(startTabLabelKey(tab.startSection)));
        return {
            ...row,
            index,
            posinset: index + 1,
            setsize: total,
            isDragging: dragging && activeDragIndex === index,
            ariaDescription:
                [tab.isBusy ? t('tabs.busy') : null, tab.isDirty ? t('tabs.unsavedChanges') : null].filter(Boolean).join(' · ') ||
                undefined,
            tabindex: tab.id === tabStopId ? 0 : -1,
            closeTabindex: row.isActive && closable ? 0 : -1,
        };
    });
});

function handleTabClick(tabId: string) {
    if (shouldSuppressClick()) {
        return;
    }
    emit('activate', tabId);
}

function handleTabFocus(tabId: string) {
    focusedTabId.value = tabId;
}

function findTabElement(tabId: string) {
    return tabBarRef.value?.querySelector<HTMLElement>(`[data-tab-id="${CSS.escape(tabId)}"]`) ?? null;
}

function focusTab(tabId: string) {
    const tab = findTabElement(tabId);
    tab?.focus({ preventScroll: true });
    tab?.scrollIntoView({ inline: 'nearest', block: 'nearest' });
}

// The strip hides its scrollbar, so the tab that becomes active scrolls into
// view itself. A reorder drag activates the tab it lifts; scrolling then would
// move the strip under the pointer.
watch(
    () => activeTabId,
    (tabId) => {
        if (tabId && !isDragging.value) {
            findTabElement(tabId)?.scrollIntoView({ inline: 'nearest', block: 'nearest' });
        }
    },
    { flush: 'post' },
);

// The closed menu hands focus to its tab, or to the tab that replaced it when
// the menu closed it, never to the invisible anchor, and only while nothing
// else has it: a control the person moved to keeps focus.
function returnFocusToTab(event: Event) {
    event.preventDefault();
    const tabId = clickedTab.value?.id ?? activeTabId;
    if (tabId && !hasFocusLeftMenu(event)) {
        focusTab(tabId);
    }
}

function handleTabKeydown(event: KeyboardEvent, tabId: string) {
    if (!hasNoShortcutModifiers(event)) {
        return;
    }
    const tabIndex = tabs.findIndex((tab) => tab.id === tabId);
    if (tabIndex < 0) {
        return;
    }

    const direction =
        event.key === 'ArrowLeft' || event.key === 'ArrowUp' ? -1 : event.key === 'ArrowRight' || event.key === 'ArrowDown' ? 1 : 0;
    const targetIndex =
        direction !== 0
            ? (tabIndex + direction + tabs.length) % tabs.length
            : event.key === 'Home'
              ? 0
              : event.key === 'End'
                ? tabs.length - 1
                : null;
    if (targetIndex !== null && targetIndex !== tabIndex) {
        const targetTab = tabs[targetIndex];
        if (!targetTab) {
            return;
        }
        event.preventDefault();
        event.stopPropagation();
        focusedTabId.value = targetTab.id;
        focusTab(targetTab.id);
        return;
    }

    if (event.key !== 'Enter' && event.key !== ' ') {
        return;
    }

    event.preventDefault();
    handleTabClick(tabId);
}

function handleAuxClick(event: MouseEvent, tabId: string) {
    if (event.button === 1 && canCloseTabs.value) {
        emit('close', tabId);
    }
}

function requestClose(tabId: string) {
    if (!canCloseTabs.value) {
        return;
    }
    emit('close', tabId);
}

async function loadWindowTransferTargets() {
    if (!canUseNativeWindowTransfers.value) {
        windowTransferTargets.value = [];
        return;
    }

    try {
        windowTransferTargets.value = await getWindowTabsCapability().listTargetWindows();
    } catch (error) {
        windowTransferTargets.value = [];
        BrowserLogger.warn('toolbar-transition', 'Failed to list target windows', error);
        presentFailureToast({
            ...captureFailureForPresentation({
                code: 'RENDERER_TAB_TRANSFER_OPERATION_FAILED',
                local: { source: 'toolbar-transition', message: 'Failed to list target windows', cause: error },
            }),
            title: t('tabs.transferErrors.targetWindowsUnavailable'),
        });
    }
}

function openTabContextMenu(event: MouseEvent, tabId: string) {
    contextMenu.value.visible = true;
    contextMenu.value.tabId = tabId;
    contextMenu.value.x = event.clientX;
    contextMenu.value.y = event.clientY;

    void loadWindowTransferTargets();
}

// The menu keeps its tab after it closes: a closing menu still accepts a click.
function runContextCommand(command: TTabContextCommand) {
    const tabId = contextMenu.value.tabId;
    if (tabId && isCommandEnabled(command)) {
        emit('tab-context-command', tabId, command);
    }
}
</script>

<style scoped>
.tab-bar {
    --app-tab-action-icon-size: 14px;
    --app-tab-dirty-dot-size: 0.4375rem;
    --app-tab-new-radius: var(--app-control-radius);
    --app-tab-max-width: 15rem;
    --app-tab-ribbon-width: 0.625rem;
    --app-tab-ribbon-height: 1.25rem;
    --app-tab-active-overlap: -1px;
    --app-tab-busy-mark-size: 0.625rem;
    --app-tab-busy-mark-stroke: 0.09375rem;
    --app-tab-list-start-padding: var(--app-space-3xl);
    --app-tab-divider: color-mix(in oklab, var(--app-border) 55%, transparent);
    --app-tab-hover-bg: color-mix(in oklab, var(--app-tabbar-bg) 55%, var(--app-bg) 45%);
    --app-tab-active-bg: var(--app-bg);
    --app-tab-active-radius: var(--app-control-radius);
    --app-editor-pane-active-tabbar-bg: color-mix(in oklab, var(--app-tabbar-bg) 86%, var(--app-text-muted) 14%);
    --app-editor-pane-active-tabbar-divider: color-mix(in oklab, var(--app-border) 60%, var(--app-text-muted) 40%);
    --app-editor-pane-active-tabbar-glow: transparent;
}

html.dark .tab-bar {
    --app-tab-hover-bg: color-mix(in oklab, var(--app-tabbar-bg) 93%, var(--app-text) 7%);
    --app-tab-active-bg: color-mix(in oklab, var(--app-bg) 86%, var(--app-text) 14%);
    --app-editor-pane-active-tabbar-bg: color-mix(in oklab, var(--app-tabbar-bg) 80%, var(--app-text-muted) 20%);
    --app-editor-pane-active-tabbar-divider: color-mix(in oklab, var(--app-border) 50%, var(--app-text-muted) 50%);
}

.tab-action-icon {
    width: var(--app-tab-action-icon-size);
    height: var(--app-tab-action-icon-size);
}

:global(.tab-context-menu) {
    min-width: min(var(--app-tab-context-menu-min-width), var(--app-floating-panel-viewport-width));
}

.tab-bar {
    display: flex;
    align-items: stretch;
    width: 100%;
    min-width: 0;
    height: var(--app-tabbar-height);
    min-height: var(--app-tabbar-height);
    background: var(--app-tabbar-bg);
    border-bottom: 1px solid var(--app-border);
    user-select: none;
    -webkit-app-region: drag;
}

.tab-bar.is-split-pane {
    transition:
        background-color var(--app-transition-quick),
        border-bottom-color var(--app-transition-quick),
        box-shadow var(--app-transition-quick);
}

.tab-bar.is-split-active-pane {
    background: var(--app-editor-pane-active-tabbar-bg);
    border-bottom-color: var(--app-editor-pane-active-tabbar-divider);
    box-shadow: inset 0 1px 0 var(--app-editor-pane-active-tabbar-glow);

    --app-tab-divider: var(--app-editor-pane-active-tabbar-divider);
    --app-tab-hover-bg: color-mix(in oklab, var(--app-editor-pane-active-tabbar-bg) 55%, var(--app-bg) 45%);
}

.tab-strip {
    display: flex;
    flex: 1;
    align-items: stretch;
    min-width: 0;
}

.tab-list {
    display: flex;
    flex: 0 1 auto;
    align-items: stretch;
    overflow: auto hidden;
    min-width: 0;
    scrollbar-width: none;
    padding-inline-start: var(--app-tab-list-start-padding);
    padding-block-start: var(--app-space-3xs);
}

.tab-list::-webkit-scrollbar {
    display: none;
}

.tab {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
    padding-block: 0;
    padding-inline: var(--app-space-9xl) calc(var(--app-tab-close-size) + var(--app-space-3xl) + var(--app-space-sm));
    min-width: calc((var(--app-tab-close-size) + var(--app-space-3xl) + var(--app-space-sm)) * 2);
    max-width: var(--app-tab-max-width);
    height: 100%;
    border: none;
    background: transparent;
    color: var(--app-text-dimmed);
    font-size: var(--app-text-size-body-sm);
    position: relative;
    touch-action: pan-x;
    -webkit-app-region: no-drag;
    transition:
        color var(--app-transition-quick),
        background-color var(--app-transition-quick);
}

.tab:not(.is-active):hover {
    color: var(--app-text);
    background: var(--app-tab-hover-bg);
}

.tab:focus {
    outline: none;
}

.tab:focus-visible {
    box-shadow: inset 0 0 0 2px var(--app-text);
}

.tab.is-active {
    padding-inline-start: calc(2 * var(--app-space-6xl) + var(--app-tab-ribbon-width));
    max-width: var(--app-content-width-xs);
    font-weight: var(--app-font-weight-medium);
    color: var(--app-text);
    background: var(--app-tab-active-bg);
    border-top-left-radius: var(--app-tab-active-radius);
    border-top-right-radius: var(--app-tab-active-radius);
    margin-bottom: var(--app-tab-active-overlap);
    z-index: var(--app-z-local-raised);
}

.tab.is-active::after {
    content: '';
    position: absolute;
    inset-block-start: 0;
    inset-inline-start: var(--app-space-6xl);
    inline-size: var(--app-tab-ribbon-width);
    block-size: var(--app-tab-ribbon-height);
    background: var(--app-primary);
    clip-path: polygon(0 0, 100% 0, 100% 100%, 50% 76%, 0 100%);
    pointer-events: none;
}

.tab-bar.is-split-pane:not(.is-split-active-pane) .tab.is-active::after {
    background: var(--app-text-dimmed);
}

@media (forced-colors: active) {
    .tab.is-active {
        border-block-end: 2px solid Highlight;
    }

    .tab:focus-visible,
    .tab-new:focus-visible {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.tab + .tab::before {
    content: '';
    position: absolute;
    inset-inline-start: 0;
    top: 28%;
    bottom: 28%;
    width: var(--app-divider-width);
    background: var(--app-tab-divider);
    pointer-events: none;
    transition: opacity var(--app-transition-quick);
}

.tab.is-active::before,
.tab.is-active + .tab::before,
.tab:hover::before,
.tab:hover + .tab::before {
    opacity: 0;
}

.tab-label {
    padding-block: var(--app-space-2xs);
    flex: 1;
    line-height: var(--app-line-height-body);
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.tab-close {
    position: absolute;
    inset-inline-end: var(--app-space-3xl);
    display: flex;
    align-items: center;
    justify-content: center;
    width: var(--app-tab-close-size);
    height: var(--app-tab-close-size);
    border: none;
    border-radius: var(--app-radius-xs);
    background: transparent;
    color: var(--app-text-dimmed);
    opacity: 0;
    transition:
        opacity var(--app-transition-fast),
        background-color var(--app-transition-fast);
}

.tab.is-dirty .tab-close {
    opacity: 1;
    color: var(--app-text-muted);
}

.tab.is-dirty .tab-close :deep(svg),
.tab.is-dirty .tab-close :deep(.iconify) {
    display: none;
}

.tab.is-dirty .tab-close::before {
    content: '';
    display: block;
    width: var(--app-tab-dirty-dot-size);
    height: var(--app-tab-dirty-dot-size);
    flex: 0 0 var(--app-tab-dirty-dot-size);
    border-radius: 50%;
    background: currentcolor;
}

.tab.is-dirty .tab-close:hover:not(:disabled)::before {
    display: none;
}

.tab.is-dirty .tab-close:hover:not(:disabled) :deep(svg),
.tab.is-dirty .tab-close:hover:not(:disabled) :deep(.iconify) {
    display: inline;
}

/* A running job in a background tab takes the dirty dot's place, so the mark
   adds no width. Active tabs already show the job in their visible pane. Hover
   still reveals the close icon; the dot returns when the job ends. */
.tab.is-busy:not(.is-active) .tab-close {
    opacity: 1;
    color: var(--app-text-muted);
}

.tab.is-busy:not(.is-active) .tab-close :deep(svg),
.tab.is-busy:not(.is-active) .tab-close :deep(.iconify) {
    display: none;
}

.tab.is-busy:not(.is-active) .tab-close::before {
    content: '';
    display: block;
    box-sizing: border-box;
    width: var(--app-tab-busy-mark-size);
    height: var(--app-tab-busy-mark-size);
    flex: 0 0 var(--app-tab-busy-mark-size);
    border: var(--app-tab-busy-mark-stroke) solid currentcolor;
    border-inline-end-color: transparent;
    border-radius: 50%;
    background: transparent;
    animation: tab-busy-spin 0.9s linear infinite;
}

.tab.is-busy:not(.is-active) .tab-close:hover:not(:disabled)::before {
    display: none;
}

.tab.is-busy:not(.is-active) .tab-close:hover:not(:disabled) :deep(svg),
.tab.is-busy:not(.is-active) .tab-close:hover:not(:disabled) :deep(.iconify) {
    display: inline;
}

html.app-low-graphics .tab.is-busy:not(.is-active) .tab-close::before {
    animation: none;
}

@media (prefers-reduced-motion: reduce) {
    .tab.is-busy:not(.is-active) .tab-close::before {
        animation: none;
    }
}

@keyframes tab-busy-spin {
    to {
        transform: rotate(360deg);
    }
}

.tab-close:disabled {
    opacity: 0.35;
}

.tab-close:focus-visible {
    opacity: 1;
    outline: 2px solid var(--app-toolbar-focus-ring);
    outline-offset: 2px;
}

.tab.is-dirty .tab-close:disabled,
.tab.is-busy:not(.is-active) .tab-close:disabled {
    opacity: 1;
}

.tab:hover .tab-close:not(:disabled),
.tab-close.is-visible:not(:disabled) {
    opacity: 1;
}

/* stylelint-disable-next-line no-descending-specificity */
.tab-close:hover:not(:disabled) {
    opacity: 1;
    background: var(--app-chrome-subtle-hover);
    color: var(--app-text);
}

.tab-new {
    display: flex;
    align-items: center;
    align-self: center;
    justify-content: center;
    flex: none;
    width: var(--app-tab-new-width);
    min-width: var(--app-tab-new-width);
    height: calc(var(--app-tabbar-height) - (var(--app-tab-new-block-inset) * 2));
    margin: var(--app-tab-new-block-inset) var(--app-space-sm);
    border: none;
    border-radius: var(--app-tab-new-radius);
    background: transparent;
    color: var(--app-text-dimmed);
    -webkit-app-region: no-drag;
    transition:
        background-color var(--app-transition-quick),
        color var(--app-transition-quick);
}

.tab-new:hover {
    background: var(--app-chrome-subtle-hover);
    color: var(--app-text);
}

.tab-new:focus {
    outline: none;
}

.tab-new:focus-visible {
    box-shadow: inset 0 0 0 2px var(--app-text);
}

.tab-bar:has(.is-dragging) .tab-list {
    overflow: visible;
}

.tab.is-dragging {
    z-index: var(--app-z-local-sticky);
    opacity: 0.7;
}

.tab-context-menu-anchor {
    position: fixed;
    width: var(--app-divider-width);
    height: var(--app-hairline-height);
    padding: 0;
    border: 0;
    opacity: 0;
    pointer-events: none;
}

html[data-shell-layout='compact'] .tab-bar {
    display: none;
}
</style>
