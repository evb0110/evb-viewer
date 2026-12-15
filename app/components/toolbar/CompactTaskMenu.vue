<template>
    <UModal
        :open="open"
        :title="title"
        :fullscreen="true"
        :transition="false"
        :content="{ onOpenAutoFocus: handleOpenAutoFocus, onCloseAutoFocus: handleCloseAutoFocus }"
        :ui="{ content: 'compact-task-menu-dialog', body: 'app-task-page-panel p-0' }"
        @update:open="handleOpenChange"
        @after:enter="focusInitial"
    >
        <template #body>
            <div
                ref="menu"
                role="menu"
                :aria-label="title"
                :tabindex="firstEnabled ? undefined : 0"
                class="compact-task-menu app-scrollbar"
                @keydown="handleKeydown"
            >
                <div
                    v-if="documentTitle"
                    class="compact-task-document"
                >
                    <strong class="compact-task-document-title">{{ documentTitle }}</strong>
                    <span class="text-muted">{{ documentDetails }}</span>
                </div>
                <div
                    v-for="(group, groupIndex) in items"
                    :key="groupIndex"
                    :class="{ 'compact-task-featured-group': group.length > 0 && group.every((item) => item.featured) }"
                >
                    <div
                        v-for="(item, itemIndex) in group"
                        :key="item.compactTab ? `${item.compactTab.paneId}:${item.compactTab.tabId}` : itemIndex"
                        :class="['compact-task-entry', { 'compact-task-entry--featured': item.featured }]"
                    >
                        <div
                            v-if="item.type === 'label' && item.slot !== 'compact-document-info'"
                            class="compact-task-label"
                        >
                            {{ item.label }}
                        </div>
                        <div
                            v-else-if="item.type === 'separator'"
                            role="separator"
                        />
                        <template v-else-if="item.onSelect">
                            <button
                                type="button"
                                :role="item.type === 'checkbox' ? 'menuitemcheckbox' : 'menuitem'"
                                :aria-checked="item.type === 'checkbox' ? Boolean(item.checked) : undefined"
                                :aria-disabled="item.disabled || undefined"
                                :disabled="item.disabled"
                                :tabindex="item === firstEnabled ? 0 : -1"
                                :class="['compact-task-action', item.class]"
                                @click="activate(item, $event)"
                            >
                                <ScanCleanupScissorsIcon
                                    v-if="item.slot === 'scan-cleanup'"
                                    class="compact-task-icon"
                                />
                                <PrintCurrentPageIcon
                                    v-else-if="item.slot === 'print-current-page'"
                                    class="compact-task-icon"
                                />
                                <UIcon
                                    v-else-if="item.icon"
                                    :name="item.icon"
                                    class="compact-task-icon"
                                />
                                <span class="overflow-menu-label compact-task-action-label">{{ item.label }}</span>
                                <UIcon
                                    v-if="item.checked"
                                    name="i-ph-check"
                                    class="compact-task-icon overflow-menu-check"
                                />
                                <UIcon
                                    v-else-if="item.isSubmenuTrigger"
                                    name="i-ph-caret-right"
                                    class="compact-task-icon"
                                />
                            </button>
                            <button
                                v-if="item.compactTab"
                                type="button"
                                role="menuitem"
                                tabindex="-1"
                                class="compact-task-tab-close"
                                :aria-label="`${closeTabLabel}: ${item.label}`"
                                @click.stop="closeTab(item.compactTab)"
                                ><UIcon name="i-ph-x"
                            /></button>
                        </template>
                    </div>
                </div>
            </div>
        </template>
    </UModal>
</template>

<script setup lang="ts">
import PrintCurrentPageIcon from '@app/components/icons/PrintCurrentPageIcon.vue';
import { ScanCleanupScissorsIcon } from '@app/modules/scan-cleanup/public/runtime';

interface ICompactMenuItem {
    label?: string;
    type?: 'label' | 'separator' | 'checkbox';
    icon?: string;
    slot?: string;
    disabled?: boolean;
    checked?: boolean;
    featured?: boolean;
    class?: string;
    isSubmenuTrigger?: boolean;
    compactTab?: { paneId: string; tabId: string };
    onSelect?: (event?: Event) => void;
}
const {
    open,
    items,
    canGoBack = false,
} = defineProps<{
    open: boolean;
    title: string;
    items: ICompactMenuItem[][];
    documentTitle?: string | undefined;
    documentDetails?: string | undefined;
    closeTabLabel?: string;
    canGoBack?: boolean;
}>();
const emit = defineEmits<{
    'update:open': [open: boolean];
    'close-tab': [tab: { paneId: string; tabId: string }];
    back: [];
}>();
const menu = useTemplateRef<HTMLElement>('menu');
let trigger: HTMLElement | null = null;
let actionChosen = false;
const firstEnabled = computed(() => items.flat().find((item) => item.onSelect && !item.disabled));
function handleOpenChange(value: boolean) {
    if (!value && canGoBack) {
        emit('back');
        void nextTick(focusInitial);
        return;
    }
    emit('update:open', value);
}
function enabledItems() {
    return [
        ...(menu.value?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not(:disabled),[role="menuitemcheckbox"]:not(:disabled)') ??
            []),
    ];
}
function focusItem(index: number) {
    const enabled = enabledItems();
    const item = enabled.at(index);
    for (const candidate of enabled) {
        candidate.tabIndex = candidate === item ? 0 : -1;
    }
    item?.focus();
    item?.scrollIntoView({ block: 'nearest' });
}
function handleOpenAutoFocus(event: Event) {
    event.preventDefault();
    focusInitial();
}
function handleCloseAutoFocus(event: Event) {
    event.preventDefault();
    if (!actionChosen && trigger?.isConnected) {
        trigger.focus();
    }
}
function focusInitial() {
    const item = enabledItems()[0];
    if (item) {
        item.tabIndex = 0;
        item.focus({ preventScroll: true });
    } else {
        menu.value?.focus({ preventScroll: true });
    }
}
watch(
    () => open,
    (value) => {
        if (value) {
            trigger = document.activeElement instanceof HTMLElement ? document.activeElement : null;
            actionChosen = false;
        }
    },
);
watch(
    () => canGoBack,
    () => {
        if (open) {
            focusInitial();
        }
    },
    { flush: 'post' },
);
function closeTab(tab: { paneId: string; tabId: string }) {
    const index = enabledItems().findIndex((item) => item === document.activeElement);
    emit('close-tab', tab);
    void nextTick(() => focusItem(Math.min(Math.max(index, 0), enabledItems().length - 1)));
}

function activate(item: ICompactMenuItem, event: MouseEvent) {
    if (item.disabled || !item.onSelect) {
        return;
    }
    const selection = new Event('select', { cancelable: true });
    item.onSelect(selection);
    if (!selection.defaultPrevented) {
        actionChosen = true;
        emit('update:open', false);
    } else {
        void nextTick(() => focusItem(0));
    }
    event.stopPropagation();
}
function handleKeydown(event: KeyboardEvent) {
    if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        if (canGoBack) {
            emit('back');
            void nextTick(focusInitial);
        } else {
            emit('update:open', false);
        }
        return;
    }
    const enabled = enabledItems();
    const index = enabled.findIndex((item) => item === document.activeElement);
    let next: number;
    switch (event.key) {
        case 'Home':
            next = 0;
            break;
        case 'End':
            next = enabled.length - 1;
            break;
        case 'ArrowDown':
            next = (index + 1) % enabled.length;
            break;
        case 'ArrowUp':
            next = (index - 1 + enabled.length) % enabled.length;
            break;
        default:
            return;
    }
    event.preventDefault();
    if (enabled.length) {
        focusItem(next);
    }
}
</script>

<style scoped>
.compact-task-menu {
    min-height: 0;
    height: 100%;
    overflow-y: auto;
    overscroll-behavior: contain;
    padding: var(--app-space-md);
}

.compact-task-document {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-xs);
    padding: var(--app-space-md);
    overflow-wrap: anywhere;
}

.compact-task-document-title {
    overflow-wrap: anywhere;
}

.compact-task-label {
    padding: var(--app-space-md);
    color: var(--ui-text-muted);
}

.compact-task-featured-group {
    display: flex;
    flex-wrap: wrap;
}

/* Featured tools share a row only while both names fit whole; enlarged text gives each its own row. */
.compact-task-featured-group > .compact-task-entry {
    flex: 1 1 0;
    min-inline-size: min(100%, max-content);
}

.compact-task-entry {
    display: flex;
    min-width: 0;
}

.compact-task-action {
    display: flex;
    min-width: 0;
    min-height: var(--app-compact-touch-target);
    width: 100%;
    align-items: center;
    gap: var(--app-space-md);
    padding: var(--app-space-md);
    text-align: start;
}

.compact-task-action-label {
    min-width: 0;
    flex: 1;
    white-space: normal;
    overflow-wrap: break-word;
}

.compact-task-icon {
    width: var(--app-toolbar-icon-size);
    height: var(--app-toolbar-icon-size);
    flex: none;
}

.compact-task-tab-close {
    width: var(--app-compact-touch-target);
    min-height: var(--app-compact-touch-target);
    flex: none;
}

.compact-task-action:disabled {
    opacity: var(--app-opacity-disabled);
}

.compact-task-action:focus-visible,
.compact-task-tab-close:focus-visible {
    outline: 2px solid var(--ui-primary);
    outline-offset: -2px;
}
</style>
