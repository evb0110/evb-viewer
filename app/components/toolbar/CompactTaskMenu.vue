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
        <template #close>
            <UButton
                data-slot="close"
                color="neutral"
                variant="ghost"
                :icon="canGoBack ? 'i-ph-arrow-left' : 'i-ph-x'"
                :aria-label="canGoBack ? t('common.back') : t('common.close')"
            />
        </template>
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
                    class="compact-task-group"
                >
                    <div
                        v-for="(item, itemIndex) in group"
                        :key="item.compactTab ? `${item.compactTab.paneId}:${item.compactTab.tabId}` : itemIndex"
                        class="compact-task-entry"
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
                                <span
                                    v-else-if="item.slot === 'facing-first-single'"
                                    class="compact-task-icon compact-task-icon--first-single"
                                    ><UIcon name="i-ph-book-open" /><span aria-hidden="true">1</span></span
                                >
                                <UIcon
                                    v-else-if="item.icon || item.compactTab"
                                    :name="item.icon ?? 'i-ph-file'"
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
                                ><UIcon
                                    name="i-ph-x"
                                    class="compact-task-icon"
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
const { t } = useTypedI18n();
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
// Entering or leaving a submenu shows that page from its top, as a new page.
watch(
    () => canGoBack,
    () => {
        if (open) {
            menu.value?.scrollTo({ top: 0 });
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
/* A Material list: 16px side insets, 56px rows, and icons the size of the top bar's,
   so rows line up whether or not they carry an icon. */
.compact-task-menu {
    min-height: 0;
    height: 100%;
    overflow-y: auto;
    overscroll-behavior: contain;
    padding-block: var(--app-space-3xl);
}

.compact-task-group + .compact-task-group:not(:empty) {
    margin-block-start: var(--app-space-3xl);
    padding-block-start: var(--app-space-3xl);
    border-block-start: var(--app-hairline-height) solid var(--ui-border);
}

/* A heading's own group stays with the rows that follow it. */
.compact-task-group:not(:has(.compact-task-action)) + .compact-task-group {
    margin-block-start: 0;
    padding-block-start: 0;
    border-block-start: 0;
}

.compact-task-document {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-xs);
    padding: var(--app-space-3xl) var(--app-compact-page-inset) var(--app-space-12xl);
    overflow-wrap: anywhere;
}

.compact-task-document-title {
    font-weight: var(--app-font-weight-semibold);
    overflow-wrap: anywhere;
}

.compact-task-label {
    padding: var(--app-space-9xl) var(--app-compact-page-inset) var(--app-space-sm);
    color: var(--ui-primary);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-semibold);
}

.compact-task-entry {
    display: flex;
    min-width: 0;
}

/* The open document is marked the way a navigation drawer marks its page. */
.compact-task-entry:has(> .compact-task-action.is-active) {
    background: var(--app-choice-selected-bg);
}

.compact-task-action {
    display: flex;
    min-width: 0;
    min-height: var(--app-compact-list-row-height);
    width: 100%;
    align-items: center;
    gap: var(--app-compact-page-inset);
    padding: var(--app-space-3xl) var(--app-compact-page-inset);
    text-align: start;
}

.compact-task-action-label {
    min-width: 0;
    flex: 1;
    white-space: normal;
    overflow-wrap: break-word;
}

.compact-task-icon {
    width: var(--app-compact-topbar-icon-size);
    height: var(--app-compact-topbar-icon-size);
    flex: none;
    color: var(--ui-text-muted);
}

.compact-task-icon--first-single {
    position: relative;
    display: inline-grid;
}

.compact-task-icon--first-single > :first-child {
    inline-size: 100%;
    block-size: 100%;
}

.compact-task-icon--first-single > :last-child {
    position: absolute;
    inset-block-end: calc(-1 * var(--app-space-3xs));
    inset-inline-end: calc(-1 * var(--app-space-sm));
    font-size: calc(var(--app-text-size-micro) / var(--app-text-zoom, 1));
    font-weight: var(--app-font-weight-semibold);
    line-height: 1;
}

.compact-task-tab-close {
    display: grid;
    place-items: center;
    width: var(--app-compact-touch-target);
    min-height: var(--app-compact-touch-target);
    margin-inline-end: var(--app-space-sm);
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
