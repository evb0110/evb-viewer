<template>
    <AppModal
        :open="open"
        :title="title"
        :fullscreen="fullscreen"
        :transition="false"
        :content="{ onOpenAutoFocus: handleOpenAutoFocus, onCloseAutoFocus: handleCloseAutoFocus }"
        content-class="compact-task-menu-dialog"
        body-class="app-task-page-panel compact-task-menu-body"
        @update:open="handleOpenChange"
        @after:enter="focusInitial"
    >
        <template #close>
            <AppButton
                color="neutral"
                variant="ghost"
                :icon="canGoBack ? 'i-ph-arrow-left' : 'i-ph-x'"
                :aria-label="canGoBack ? t('common.back') : t('common.close')"
                @keydown.esc="handleSearchKeydown"
            />
        </template>
        <template #body>
            <div
                v-if="searchGroups"
                class="compact-task-search"
                @keydown="handleSearchKeydown"
            >
                <AppSearchInput
                    ref="search"
                    v-model="query"
                    icon="i-ph-magnifying-glass"
                    :placeholder="t('mobile.searchTools')"
                    :aria-label="t('mobile.searchTools')"
                    enterkeyhint="search"
                    autocomplete="off"
                    :spellcheck="false"
                />
                <span
                    role="status"
                    :class="resultCount ? 'app-visually-hidden' : 'compact-task-empty'"
                    >{{
                        filtering ? (resultCount ? t('mobile.toolResults', { count: resultCount }) : t('searchResults.noResults')) : ''
                    }}</span
                >
            </div>
            <div
                ref="menu"
                role="menu"
                :aria-label="title"
                v-show="!filtering || resultCount > 0"
                :tabindex="firstEnabled ? undefined : 0"
                class="compact-task-menu app-scrollbar"
                :class="{ 'compact-task-menu--floating': !fullscreen }"
                @keydown="handleKeydown"
            >
                <div
                    v-if="documentTitle && !filtering"
                    class="compact-task-document"
                >
                    <strong class="compact-task-document-title">{{ documentTitle }}</strong>
                    <span class="compact-task-document-details">{{ documentDetails }}</span>
                </div>
                <div
                    v-for="(group, groupIndex) in visibleGroups"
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
                            <!-- ARIA separates consecutive sets of radio items in one menu. -->
                            <div
                                v-if="itemIndex > 0 && item.radioGroup !== group[itemIndex - 1]?.radioGroup"
                                role="separator"
                            />
                            <button
                                type="button"
                                :role="item.radioGroup ? 'menuitemradio' : item.type === 'checkbox' ? 'menuitemcheckbox' : 'menuitem'"
                                :aria-checked="item.radioGroup || item.type === 'checkbox' ? Boolean(item.checked) : undefined"
                                :aria-current="!item.radioGroup && !item.type && (item.isCurrent || item.checked) ? 'true' : undefined"
                                :data-submenu-id="item.submenuId"
                                :aria-haspopup="item.submenuId ? 'menu' : undefined"
                                :aria-disabled="item.disabled || undefined"
                                :disabled="item.disabled"
                                :tabindex="item === firstEnabled ? 0 : -1"
                                :class="['compact-task-action', item.class]"
                                @click="activate(item, $event)"
                            >
                                <ScanCleanupScissorsIcon
                                    v-if="item.slot === 'scan-cleanup'"
                                    class="compact-task-icon toolbar-menu-scan-cleanup-icon"
                                />
                                <PrintCurrentPageIcon
                                    v-else-if="item.slot === 'print-current-page'"
                                    class="compact-task-icon"
                                />
                                <span
                                    v-else-if="item.slot === 'facing-first-single'"
                                    class="compact-task-icon compact-task-icon--first-single"
                                    ><AppIcon name="i-ph-book-open" /><span aria-hidden="true">1</span></span
                                >
                                <AppIcon
                                    v-else-if="item.icon || item.compactTab"
                                    :name="item.icon ?? 'i-ph-file'"
                                    class="compact-task-icon"
                                />
                                <span class="overflow-menu-label compact-task-action-label">{{ item.label }}</span>
                                <AppIcon
                                    v-if="item.checked"
                                    name="i-ph-check"
                                    class="compact-task-icon overflow-menu-check"
                                />
                                <AppIcon
                                    v-else-if="item.submenuId"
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
                                ><AppIcon
                                    name="i-ph-x"
                                    class="compact-task-icon"
                            /></button>
                        </template>
                    </div>
                </div>
            </div>
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import { matchUiLabels } from '@app/utils/matchUiLabels';
import AppSearchInput from '@app/components/AppSearchInput.vue';
import { useBackDismissal } from '@app/composables/androidBackStack';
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
    submenuId?: string;
    searchText?: string;
    radioGroup?: string;
    isCurrent?: boolean;
    compactTab?: { paneId: string; tabId: string };
    onSelect?: (event?: Event) => void;
}
const {
    open,
    items,
    searchGroups,
    canGoBack = false,
    fullscreen = true,
} = defineProps<{
    open: boolean;
    title: string;
    items: ICompactMenuItem[][];
    searchGroups?: ICompactMenuItem[][] | undefined;
    documentTitle?: string | undefined;
    documentDetails?: string | undefined;
    closeTabLabel?: string;
    canGoBack?: boolean;
    fullscreen?: boolean;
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
const search = useTemplateRef<InstanceType<typeof AppSearchInput>>('search');
const query = ref('');
let parentPosition: { id: string; scrollTop: number } | null = null;

const filtering = computed(() => Boolean(searchGroups && query.value.trim()));
const visibleGroups = computed(() => {
    if (!filtering.value || !searchGroups) {
        return items;
    }
    const includes = matchUiLabels(query.value);
    return searchGroups.flatMap((group) => {
        const heading = group.find((item) => item.type === 'label');
        // A search for OCR should focus Recognize text before tools that
        // only match because they are in the Scan & OCR group.
        const direct: ICompactMenuItem[] = [];
        const related: ICompactMenuItem[] = [];
        for (const item of group) {
            if (!item.onSelect) {
                continue;
            }
            if (includes(item.label ?? '', item.searchText ?? '')) {
                direct.push(item);
            } else if (heading && includes(heading.label ?? '', item.label ?? '', item.searchText ?? '')) {
                related.push(item);
            }
        }
        const matches = [...direct, ...related];
        return matches.length ? [heading ? [heading, ...matches] : matches] : [];
    });
});
const commands = computed(() => visibleGroups.value.flat().filter((item) => item.onSelect));
const resultCount = computed(() => commands.value.length);
const firstEnabled = computed(() => commands.value.find((item) => !item.disabled));

function clearFilter() {
    query.value = '';
    void nextTick(focusInitial);
}

useBackDismissal(() => open && filtering.value, clearFilter);
watch(
    query,
    () => {
        if (menu.value) {
            menu.value.scrollTop = 0;
            // Reused rows may still carry an arrow-key tab stop from a previous query.
            resetTabStop();
        }
    },
    { flush: 'post' },
);

function handleSearchKeydown(event: KeyboardEvent) {
    if (event.isComposing) {
        return;
    }
    if (event.target instanceof HTMLInputElement && (event.key === 'ArrowDown' || event.key === 'Enter' || event.key === 'End')) {
        // IME Search moves to a result; it must never run a destructive command.
        event.preventDefault();
        event.stopPropagation();
        focusItem(event.key === 'End' ? -1 : 0);
    } else if (event.key === 'Escape' && filtering.value) {
        event.preventDefault();
        event.stopPropagation();
        clearFilter();
    }
}

function handleOpenChange(value: boolean) {
    if (!value && canGoBack) {
        emit('back');
        return;
    }
    emit('update:open', value);
}
function enabledItems() {
    return [...(menu.value?.querySelectorAll<HTMLButtonElement>('button[role^="menuitem"]:not(:disabled)') ?? [])];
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
function resetTabStop() {
    const enabled = enabledItems();
    for (const button of enabled) {
        button.tabIndex = button === enabled[0] ? 0 : -1;
    }
    return enabled[0];
}
function focusInitial() {
    const first = resetTabStop();
    if (!fullscreen && search.value) {
        search.value.focus();
        return;
    }
    if (first) {
        first.focus({ preventScroll: true });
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
        } else {
            query.value = '';
            parentPosition = null;
        }
    },
);
// Opening a section starts at its top. Back restores the row the user
// chose and its scroll position, even when coming from the bottom of View.
watch(
    () => canGoBack,
    (inSection) => {
        if (!open || !menu.value) {
            return;
        }
        if (!inSection && parentPosition) {
            menu.value.scrollTop = parentPosition.scrollTop;
            const id = parentPosition.id;
            parentPosition = null;
            const index = enabledItems().findIndex((item) => item.dataset.submenuId === id);
            if (index >= 0) {
                focusItem(index);
                return;
            }
        }
        menu.value.scrollTop = 0;
        focusInitial();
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
    if (item.submenuId) {
        parentPosition = {
            id: item.submenuId,
            scrollTop: menu.value?.scrollTop ?? 0,
        };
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
    if (event.key === 'Escape' || (canGoBack && event.key === 'ArrowLeft')) {
        event.preventDefault();
        event.stopPropagation();
        if (filtering.value) {
            clearFilter();
        } else {
            handleOpenChange(false);
        }
        return;
    }
    if (event.key === 'ArrowRight' && event.target instanceof HTMLButtonElement && event.target.dataset.submenuId) {
        event.preventDefault();
        event.target.click();
        return;
    }
    const enabled = enabledItems();
    const index = enabled.findIndex((item) => item === document.activeElement);
    if (search.value && (event.key === '/' || (event.key === 'ArrowUp' && index === 0))) {
        event.preventDefault();
        search.value.focus();
        return;
    }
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
/* Touch rows share the top bar's insets and icon sizes. */
.compact-task-menu {
    min-height: 0;
    height: 100%;
    overflow-y: auto;
    overscroll-behavior: contain;
    padding-block: var(--app-space-3xl);
}

.compact-task-search {
    display: grid;
    flex: none;
    padding: var(--app-space-3xl) var(--app-compact-page-inset) 0;
}

.compact-task-empty:not(:empty) {
    padding-block: var(--app-space-9xl);
    color: var(--app-text-muted);
}

.compact-task-group + .compact-task-group:not(:empty) {
    margin-block-start: var(--app-space-3xl);
    padding-block-start: var(--app-space-3xl);
    border-block-start: var(--app-hairline-height) solid var(--app-border);
}

/* A heading's own group stays with the rows that follow it. */
.compact-task-group:not(:has(.compact-task-action)) + .compact-task-group {
    margin-block-start: 0;
    padding-block-start: 0;
    border-block-start: 0;
}

/* The menu body runs edge to edge; its rows own their insets. */
:global(.compact-task-menu-body) {
    padding: 0;
}

.compact-task-document-details {
    color: var(--app-text-muted);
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
    color: var(--app-primary);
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
    color: var(--app-text-muted);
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
    outline: 2px solid var(--app-primary);
    outline-offset: -2px;
}

:global(.compact-task-menu-dialog.app-modal--floating) {
    inline-size: min(29rem, var(--app-floating-panel-viewport-width));
    block-size: min(45rem, calc(100dvh - 2 * var(--app-overlay-viewport-gutter)));

    --app-compact-page-inset: var(--app-space-16xl);
}

:global(.compact-task-menu-dialog.app-modal--floating > .compact-task-menu-body) {
    display: flex;
    flex-direction: column;
    overflow: hidden;
    min-block-size: 0;
}

/* The directory should show its final group without scrolling on a laptop.
   Keep the search field in place while the number of results changes. */
@media (pointer: fine) {
    .compact-task-menu--floating {
        --app-compact-list-row-height: var(--app-control-height-sm);
        --app-compact-topbar-icon-size: var(--app-toolbar-icon-size);
    }

    .compact-task-menu--floating .compact-task-document {
        flex-flow: row wrap;
        align-items: baseline;
        justify-content: space-between;
        column-gap: var(--app-space-3xl);
        padding-block: var(--app-space-3xl);
        font-size: var(--app-text-size-body-sm);
    }

    .compact-task-menu--floating .compact-task-group + .compact-task-group:not(:empty) {
        margin-block-start: var(--app-space-sm);
        padding-block-start: var(--app-space-sm);
    }

    .compact-task-menu--floating .compact-task-label {
        padding-block: var(--app-space-sm);
    }

    .compact-task-menu--floating .compact-task-action {
        padding-block: var(--app-space-sm);
        gap: var(--app-space-9xl);
    }
}

.compact-task-action.compact-save-primary {
    color: var(--app-primary);
    font-weight: var(--app-font-weight-semibold);
}

@media (hover: hover) {
    .compact-task-action:hover:not(:disabled) {
        color: var(--app-primary);
        background: var(--app-toolbar-control-active-bg);
    }
}
</style>
