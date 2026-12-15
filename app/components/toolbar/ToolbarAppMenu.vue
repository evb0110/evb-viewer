<template>
    <nav
        v-if="isBrowserRuntime"
        class="app-menu-bar"
        :aria-label="t('toolbar.appMenu')"
    >
        <Teleport
            v-if="isPortalMounted"
            to="body"
        >
            <div :data-text-edit-menu="menuPortalId" />
        </Teleport>
        <button
            v-if="isCompactViewport"
            type="button"
            data-text-edit-menu
            :class="['app-menu-trigger', { 'is-open': menuOpen }]"
            :aria-label="
                compactTabCount >= 2 && isCompactViewport ? t('mobile.openTabCount', { count: compactTabCount }) : t('toolbar.appMenu')
            "
            aria-haspopup="menu"
            :aria-expanded="menuOpen"
            @pointerdown.capture="captureTextEditSource()"
            @mousedown.prevent
            @click="menuOpen = true"
        >
            <UIcon
                name="i-ph-list"
                class="app-menu-trigger-icon"
            />
            <span
                v-if="isCompactViewport && compactTabCount >= 2"
                class="compact-tab-count"
                aria-hidden="true"
                >{{ compactTabCount }}</span
            >
            <span class="app-menu-trigger-label">{{ t('toolbar.appMenu') }}</span>
            <UIcon
                name="i-ph-caret-down"
                class="app-menu-trigger-chevron"
            />
        </button>
        <UDropdownMenu
            v-else
            v-model:open="menuOpen"
            :modal="false"
            :items="appMenuItems"
            :content="menuContentOptions"
            :portal="isPortalMounted ? menuPortalSelector : 'body'"
            :ui="appMenuUi"
        >
            <button
                type="button"
                data-text-edit-menu
                :class="['app-menu-trigger', { 'is-open': menuOpen }]"
                :aria-label="
                    compactTabCount >= 2 && isCompactViewport ? t('mobile.openTabCount', { count: compactTabCount }) : t('toolbar.appMenu')
                "
                aria-haspopup="menu"
                :aria-expanded="menuOpen"
                @pointerdown.capture="captureTextEditSource()"
                @mousedown.prevent
            >
                <UIcon
                    name="i-ph-list"
                    class="app-menu-trigger-icon"
                />
                <span
                    v-if="isCompactViewport && compactTabCount >= 2"
                    class="compact-tab-count"
                    aria-hidden="true"
                    >{{ compactTabCount }}</span
                >
                <span class="app-menu-trigger-label">{{ t('toolbar.appMenu') }}</span>
                <UIcon
                    name="i-ph-caret-down"
                    class="app-menu-trigger-chevron"
                />
            </button>

            <template #print-current-page-leading>
                <PrintCurrentPageIcon class="app-menu-icon toolbar-menu-icon" />
            </template>

            <template #facing-first-single-leading>
                <span class="app-menu-icon toolbar-menu-icon toolbar-menu-icon--facing-first-single">
                    <UIcon
                        name="i-ph-book-open"
                        class="size-[var(--app-toolbar-icon-size)]"
                    />
                    <span
                        class="toolbar-menu-icon-badge"
                        aria-hidden="true"
                        >1</span
                    >
                </span>
            </template>

            <template #item-trailing="{ item }">
                <button
                    v-if="getCompactTab(item)"
                    type="button"
                    class="compact-tab-close"
                    :aria-label="`${t('menu.closeTab')}: ${getCompactTab(item)?.label}`"
                    @pointerdown.stop
                    @pointerup.stop
                    @keydown.enter.stop
                    @keydown.space.stop
                    @click.stop.prevent="closeCompactTab(item)"
                    ><UIcon name="i-ph-x"
                /></button>
                <UIcon
                    v-else-if="hasMenuChildren(item)"
                    name="i-ph-caret-right"
                    class="app-menu-submenu-icon"
                />
                <span
                    v-else-if="getMenuShortcut(item)"
                    class="app-menu-shortcut toolbar-menu-shortcut"
                >
                    {{ getMenuShortcut(item) }}
                </span>
            </template>
        </UDropdownMenu>
        <CompactTaskMenu
            v-if="isCompactViewport"
            v-model:open="menuOpen"
            :title="t('toolbar.appMenu')"
            :items="appMenuItems"
            :close-tab-label="t('menu.closeTab')"
            :can-go-back="activeSubmenuTrail.length > 0"
            @back="goBackCompactMenu"
            @close-tab="emit('close-tab', $event.paneId, $event.tabId)"
        />
    </nav>
</template>

<script setup lang="ts">
import CompactTaskMenu from '@app/components/toolbar/CompactTaskMenu.vue';
import { useBackDismissal } from '@app/composables/androidBackStack';
import { useEventListener } from '@vueuse/core';
import { useManagedLibrary } from '@app/composables/useManagedLibrary';
import { useShortcutLabels } from '@app/constants/shortcuts';
import PrintCurrentPageIcon from '@app/components/icons/PrintCurrentPageIcon.vue';
import { isReaderPrintCommandDisabled } from '@app/utils/isReaderPrintCommandDisabled';
import { useRuntimeEnvironment } from '@app/composables/useRuntimeEnvironment';
import { getReaderCommandMenuIcon } from '@app/utils/readerCommandIcons';
import { useMenuFocusPreservation } from '@app/composables/useMenuFocusPreservation';
import { keepMovedFocus } from '@app/utils/menuFocus';
import { resolveRendererAppVersion } from '@app/utils/appVersion';
import { useBrowserMenuItems, type IBrowserMenuCommandItem } from '@app/composables/useBrowserMenuItems';
import type { ICompactTabGroup } from '@app/types/tabs';
import type { TSharePdfState } from '@app/types/workspaceExpose';
import { useRecentFiles } from '@app/composables/useRecentFiles';
import { dispatchBrowserMenuEvent } from '@app/platform/browserMenuBar';

const { t } = useTypedI18n();
const { isBrowserRuntime } = useRuntimeEnvironment();
const appVersion = resolveRendererAppVersion();
const { recentFiles } = useRecentFiles();
const openLibrary = useManagedLibrary();

type TToolbarAppMenuItem = IToolbarAppMenuStructuralItem | IBrowserMenuCommandItem | IToolbarAppMenuSubmenuItem;

interface IToolbarAppMenuStructuralItem {
    type: 'label' | 'separator';
    label?: string;
    class?: string;
}

interface IToolbarAppMenuSubmenuItem {
    label: string;
    icon: string;
    children: TToolbarAppMenuItem[];
}

interface IProps {
    open: boolean;
    hasPdf: boolean;
    canPrint?: boolean;
    canSave: boolean;
    saveLabel?: string | undefined;
    sharePdfState?: TSharePdfState | undefined;
    canSaveAs?: boolean;
    canRepairSave: boolean;
    canOptimizePdf: boolean;
    canUndo: boolean;
    canRedo: boolean;
    canExportDocx: boolean;
    isAnySaving: boolean;
    isHistoryBusy: boolean;
    isExportingDocx: boolean;
    isPreparingPrint: boolean;
    isDjvuMode: boolean;
    documentBusy?: boolean;
    compactTabGroups?: ICompactTabGroup[];
}

const {
    compactTabGroups = [],
    canExportDocx,
    canRedo,
    canOptimizePdf,
    canRepairSave,
    canSave,
    saveLabel,
    sharePdfState,
    canSaveAs = true,
    canPrint = true,
    canUndo,
    documentBusy,
    hasPdf,
    isAnySaving,
    isDjvuMode,
    isExportingDocx,
    isHistoryBusy,
    isPreparingPrint,
    open,
} = defineProps<IProps>();

// Combine Files and Convert to PDF are the browser's own entries; desktop's
// menu has no event for them.
const emit = defineEmits<{
    'update:open': [value: boolean];
    'combine-files': [];
    'convert-to-pdf': [];
    'activate-tab': [paneId: string, tabId: string];
    'close-tab': [paneId: string, tabId: string];
    'new-tab': [];
    'open-settings': [];
}>();

const shortcutLabels = useShortcutLabels();
// The state the renderer reports for desktop's native menu (useMenuSync); the
// items below that desktop's menu also shows take their availability from it.
const { menuState, createMenuEventItem, sharePdfItems } = useBrowserMenuItems(close);
const hasInteractiveDocument = computed(() => hasPdf && documentBusy !== true);
const hasExportableRasterSource = computed(() => (hasPdf || isDjvuMode) && documentBusy !== true);
const isPrintCommandDisabled = computed(() =>
    isReaderPrintCommandDisabled({
        hasInteractiveDocument: hasInteractiveDocument.value,
        canPrint,
        isPreparingPrint,
        isAnySaving,
        isHistoryBusy,
    }),
);
const isExportDocxCommandDisabled = computed(
    () => !isExportingDocx && (!hasInteractiveDocument.value || isDjvuMode || !canExportDocx || isAnySaving || isHistoryBusy),
);
const menuContentOptions = {
    side: 'bottom' as const,
    align: 'start' as const,
    sideOffset: 8,
    collisionPadding: 8,
    onPointerDownOutside: (event: CustomEvent<{ originalEvent: Event }>) =>
        inTextEditMenu(event.detail.originalEvent.target) || (textEditSource.value = null),
    onCloseAutoFocus: (event: Event) => {
        // Dismissing the menu returns to the text it was opened over.
        const source = textEditSource.value;
        textEditSource.value = null;
        const active = document.activeElement;
        if (source !== null && (active === document.body || inTextEditMenu(active)) && restoreTextEditSource(source)) {
            event.preventDefault();
            return;
        }
        keepMovedFocus(event);
    },
};

// Cut, Copy, Paste and Select All act on what had input before the menu opened,
// borrowed for this opening only, in an active workspace. The menu is not modal,
// as a focus trap would take back the focus they restore; its trigger takes none.
const isPortalMounted = ref(false);
const menuPortalId = useId().replace(/[^a-zA-Z0-9_-]/g, '');
const menuPortalSelector = `[data-text-edit-menu="${menuPortalId}"]`;
const inTextEditMenu = (node: EventTarget | null) => node instanceof Element && node.closest('[data-text-edit-menu]') !== null;

onMounted(() => {
    isPortalMounted.value = true;
});
interface ITextEditSource {
    element: HTMLElement;
    /** The element had focus, so restoring it must regain focus. */
    focused: boolean;
    selection:
        | {
              start: number;
              end: number;
              direction: 'forward' | 'backward' | 'none';
          }
        | Range[];
}
const textEditSource = shallowRef<ITextEditSource | null>(null);
const toast = useToast();

function textControl(element: Element | null) {
    if (element instanceof HTMLTextAreaElement) {
        return element;
    }
    if (!(element instanceof HTMLInputElement)) {
        return null;
    }
    try {
        return element.selectionStart === null ? null : element;
    } catch {
        return null;
    }
}

function editingHost(element: Element | null) {
    let host = element instanceof HTMLElement && element.isContentEditable ? element : null;
    while (host?.parentElement?.isContentEditable) {
        host = host.parentElement;
    }
    return host;
}

function currentRanges() {
    const selection = window.getSelection();
    return selection === null ? [] : Array.from({ length: selection.rangeCount }, (_, index) => selection.getRangeAt(index).cloneRange());
}

function readTextEditSource(focused: Element | null): ITextEditSource | null {
    const owner = focused instanceof HTMLElement && focused !== document.body && !inTextEditMenu(focused) ? focused : null;
    const control = textControl(owner);
    const host = editingHost(owner);
    // A focused annotation keeps its own selection routing, with or without selected text.
    const annotation = owner?.closest('.pdf-annotation-editor-layer') ? owner : null;
    const ranges = currentRanges();
    const selected = ranges.filter((range) => !range.collapsed);
    // Selected document text leaves focus on the page; its range is the source.
    const container = selected[0]?.commonAncestorContainer;
    const focusedSource = control ?? host ?? annotation;
    const element = focusedSource ?? (container instanceof HTMLElement ? container : (container?.parentElement ?? null));
    if (element === null || inTextEditMenu(element)) {
        return null;
    }
    return {
        element,
        focused: focusedSource !== null,
        selection:
            control === null
                ? host === null
                    ? selected
                    : ranges
                : {
                      start: control.selectionStart ?? 0,
                      end: control.selectionEnd ?? 0,
                      direction: control.selectionDirection ?? 'none',
                  },
    };
}

function captureTextEditSource(focused: Element | null = document.activeElement) {
    // The open menu's own trigger dismisses it; the source stays for that dismissal.
    if (!menuOpen.value) {
        textEditSource.value = readTextEditSource(focused);
    }
}

// Keyboard entry: focus leaving a source for this menu names the source.
useEventListener(
    typeof document === 'undefined' ? undefined : document,
    'focusout',
    (event: FocusEvent) => {
        if (inTextEditMenu(event.relatedTarget) && event.target instanceof Element && !inTextEditMenu(event.target)) {
            captureTextEditSource(event.target);
        }
    },
    { capture: true },
);

function isTextEditSourceCurrent(source: ITextEditSource) {
    return (
        source.element.isConnected &&
        source.element.closest('[data-workspace-active]')?.getAttribute('data-workspace-active') !== 'false' &&
        (!Array.isArray(source.selection) ||
            source.selection.every((range) => range.startContainer.isConnected && range.endContainer.isConnected))
    );
}

function restoreTextEditSource(source: ITextEditSource) {
    if (!isTextEditSourceCurrent(source)) {
        return false;
    }
    source.element.focus({ preventScroll: true });
    if (Array.isArray(source.selection)) {
        const selection = window.getSelection();
        selection?.removeAllRanges();
        for (const range of source.selection) {
            selection?.addRange(range);
        }
    } else {
        (source.element as HTMLInputElement).setSelectionRange(source.selection.start, source.selection.end, source.selection.direction);
    }
    return !source.focused || source.element.contains(document.activeElement);
}

function textEditState() {
    const source = textEditSource.value;
    const control = source === null ? null : textControl(source.element);
    const writable = control !== null ? !control.readOnly && !control.disabled : source !== null && editingHost(source.element) !== null;
    const selected =
        source !== null &&
        (Array.isArray(source.selection)
            ? source.selection.some((range) => !range.collapsed)
            : source.selection.start !== source.selection.end);
    const secret = control?.type === 'password';
    return {
        canCut: writable && selected && !secret,
        canCopy: selected && !secret,
        canPaste: writable,
    };
}

function warnTextEdit(key: 'menu.cutUnavailable' | 'menu.copyUnavailable' | 'menu.pasteUnavailable', shortcut: string) {
    toast.add({
        color: 'warning',
        title: t(key, { shortcut }),
    });
}

function takeTextEditSource() {
    const source = textEditSource.value;
    textEditSource.value = null;
    close();
    return source !== null && restoreTextEditSource(source) ? source : null;
}

/** The browser's own editing command: no other API keeps its clipboard trust, selection and undo. */
function runEditingCommand(command: 'cut' | 'copy' | 'insertText', value?: string) {
    // An engine without it offers its keyboard shortcuts only; the caller says so.
    return typeof document.execCommand === 'function' && document.execCommand(command, false, value);
}

function runNativeTextEdit(command: 'cut' | 'copy') {
    // Inside the trusted selection event, so the browser keeps its own
    // clipboard, selection and undo semantics.
    if (takeTextEditSource() === null || !runEditingCommand(command)) {
        warnTextEdit(command === 'cut' ? 'menu.cutUnavailable' : 'menu.copyUnavailable', shortcutLabels.value[command]);
    }
}

/** The target's text and exact selection: a moved caret is a changed target. */
function snapshotTextEditTarget(source: ITextEditSource): unknown[] {
    const control = textControl(source.element);
    return control === null
        ? [
              source.element.textContent,
              ...currentRanges().flatMap((range) => [range.startContainer, range.startOffset, range.endContainer, range.endOffset]),
          ]
        : [control.value, control.selectionStart, control.selectionEnd];
}

const isSameSnapshot = (left: unknown[], right: unknown[]) =>
    left.length === right.length && left.every((value, index) => value === right[index]);

function pasteText() {
    const source = takeTextEditSource();
    const read = navigator.clipboard?.readText;
    if (source === null || read === undefined) {
        warnTextEdit('menu.pasteUnavailable', shortcutLabels.value.paste);
        return;
    }
    const before = snapshotTextEditTarget(source);
    // Read within the user's activation; the permission prompt, if any, is the browser's.
    void navigator.clipboard.readText().then(
        (text) => {
            if (text === '') {
                toast.add({
                    color: 'warning',
                    title: t('menu.clipboardEmpty'),
                });
            } else if (
                !isTextEditSourceCurrent(source) ||
                !source.element.contains(document.activeElement) ||
                !isSameSnapshot(snapshotTextEditTarget(source), before)
            ) {
                toast.add({
                    color: 'warning',
                    title: t('menu.pasteTargetChanged'),
                });
            } else if (!runEditingCommand('insertText', text)) {
                warnTextEdit('menu.pasteUnavailable', shortcutLabels.value.paste);
            }
        },
        () => warnTextEdit('menu.pasteUnavailable', shortcutLabels.value.paste),
    );
}

function selectAllText() {
    takeTextEditSource();
    dispatchBrowserMenuEvent('onMenuSelectAll');
}
const appMenuUi = {
    content: 'app-menu toolbar-menu-panel',
    viewport: 'divide-y-0 p-1',
    group: 'app-menu-section toolbar-menu-section p-0',
    label: 'app-menu-section-header toolbar-menu-section-header',
    separator: 'app-menu-divider toolbar-menu-divider',
    item: 'app-menu-item toolbar-menu-item',
    itemLeadingIcon: 'app-menu-icon toolbar-menu-icon',
    itemLabel: 'app-menu-label toolbar-menu-label',
    itemTrailing: 'app-menu-trailing',
};

const menuOpen = computed({
    get: () => open,
    set: (open: boolean) => emit('update:open', open),
});
const { isCompactViewport } = useCompactViewport();
const activeSubmenuTrail = shallowRef<string[]>([]);
function goBackCompactMenu() {
    activeSubmenuTrail.value = activeSubmenuTrail.value.slice(0, -1);
}
useBackDismissal(() => menuOpen.value && isCompactViewport.value && activeSubmenuTrail.value.length > 0, goBackCompactMenu);

watch([menuOpen, isCompactViewport], ([isOpen, isCompact]) => {
    if (!isOpen || !isCompact) {
        activeSubmenuTrail.value = [];
    }
});

// The dropdown keys its groups and entries by position, so each top-level
// section is a group of its own: Pages coming or going with the active
// document never turns an open View or Help submenu into another one.
const desktopMenuItems = computed((): TToolbarAppMenuItem[][] => [
    buildFileItems(),
    buildEditItems(),
    (menuState.value?.supportsPdfMutation ?? menuState.value?.hasDocument)
        ? [createSubmenu(t('menu.pages'), 'i-ph-files', buildPagesItems())]
        : [],
    [createSubmenu(t('menu.view'), 'i-ph-eye', buildViewItems())],
    [
        createSubmenu(t('menu.help'), 'i-ph-question', [
            {
                label: t('menu.acknowledgements'),
                icon: 'i-ph-info',
                onSelect: () => {
                    close();
                    void navigateTo('/about');
                },
            },
            { type: 'separator' },
            {
                type: 'label',
                label: t('about.version', { version: appVersion }),
                class: 'app-menu-version',
            },
        ]),
    ],
]);

function isSubmenuItem(item: TToolbarAppMenuItem): item is IToolbarAppMenuSubmenuItem {
    return 'children' in item;
}

function toCompactMenuGroup(items: TToolbarAppMenuItem[], trail: readonly string[]): TToolbarAppMenuItem[] {
    return items.map((item) => {
        if (!isSubmenuItem(item)) {
            return item;
        }
        return {
            label: item.label,
            icon: item.icon,
            isSubmenuTrigger: true,
            onSelect: (event?: Event) => {
                event?.preventDefault();
                activeSubmenuTrail.value = [...trail, item.label];
            },
        };
    });
}

function libraryItems(): IBrowserMenuCommandItem[] {
    if (!openLibrary) {
        return [];
    }
    return [
        {
            label: t('localPdf.library'),
            icon: 'i-ph-folder',
            onSelect: () => {
                close();
                openLibrary();
            },
        },
    ];
}

const compactTabCount = computed(() => compactTabGroups.reduce((count, group) => count + group.rows.length, 0));
const compactRootGroups = computed<TToolbarAppMenuItem[][]>(() => [
    [{ type: 'label', label: t('mobile.documents') }],
    ...compactTabGroups.map((group, index): TToolbarAppMenuItem[] => [
        ...(compactTabGroups.length > 1 ? [{ type: 'label' as const, label: t('mobile.paneGroup', { index: index + 1 }) }] : []),
        ...group.rows.map((row): IBrowserMenuCommandItem => ({
            label: row.label,
            ...(row.isActive ? { class: 'is-active' } : {}),
            ...(row.isDirty || row.isBusy ? { icon: row.isBusy ? 'i-ph-circle-notch' : 'i-ph-warning-circle' } : {}),
            compactTab: { paneId: group.id, tabId: row.id },
            onSelect: () => {
                emit('activate-tab', group.id, row.id);
                close();
            },
        })),
    ]),
    [
        {
            label: t('menu.newTab'),
            icon: 'i-ph-plus',
            onSelect: () => {
                emit('new-tab');
                close();
            },
        },
        createMenuEventItem('onMenuOpenPdf', t('menu.openFile'), getReaderCommandMenuIcon('open-file')),
        ...libraryItems(),
    ],
    [
        { type: 'label', label: t('mobile.workspace') },
        createSubmenu(t('menu.openRecent'), 'i-ph-clock', buildOpenRecentItems()),
        {
            label: t('menu.combineFiles'),
            icon: 'i-ph-stack-plus',
            onSelect: () => {
                emit('combine-files');
                close();
            },
        },
    ],
    [
        { type: 'label', label: t('mobile.app') },
        {
            label: t('toolbar.settings'),
            icon: 'i-ph-gear',
            onSelect: () => {
                emit('open-settings');
                close();
            },
        },
        {
            label: t('menu.acknowledgements'),
            icon: 'i-ph-info',
            onSelect: () => {
                close();
                void navigateTo('/about');
            },
        },
        { type: 'label', label: t('about.version', { version: appVersion }), class: 'app-menu-version' },
    ],
]);

// Narrow screens lack horizontal room for cascading flyout submenus, so
// submenus drill down in place inside the single menu panel.
const appMenuItems = computed((): TToolbarAppMenuItem[][] => {
    const rootGroups = isCompactViewport.value ? compactRootGroups.value : desktopMenuItems.value;
    if (!isCompactViewport.value) {
        return rootGroups;
    }
    const trail = activeSubmenuTrail.value;
    if (trail.length === 0) {
        return rootGroups.map((group) => toCompactMenuGroup(group, []));
    }

    let currentItems: TToolbarAppMenuItem[] = rootGroups.flat();
    const resolvedTrail: string[] = [];
    for (const stepLabel of trail) {
        const match = currentItems.find((candidate) => isSubmenuItem(candidate) && candidate.label === stepLabel);
        if (!match || !isSubmenuItem(match)) {
            return rootGroups.map((group) => toCompactMenuGroup(group, []));
        }
        resolvedTrail.push(match.label);
        currentItems = match.children;
    }

    const currentTitle = resolvedTrail.at(-1) ?? '';
    return [
        [
            {
                label: t('common.back'),
                icon: 'i-ph-caret-left',
                onSelect: (event?: Event) => {
                    event?.preventDefault();
                    activeSubmenuTrail.value = resolvedTrail.slice(0, -1);
                },
            },
        ],
        [
            {
                type: 'label',
                label: currentTitle,
            },
            ...toCompactMenuGroup(currentItems, resolvedTrail),
        ],
    ];
});
useMenuFocusPreservation(
    () => menuOpen.value,
    () => appMenuItems.value,
    '.app-menu.toolbar-menu-panel',
);

function buildFileItems(): TToolbarAppMenuItem[] {
    const writeBlocked = !hasInteractiveDocument.value || isAnySaving || isHistoryBusy;
    const items: TToolbarAppMenuItem[] = [
        {
            type: 'label',
            label: t('menu.file'),
        },
        ...libraryItems(),
        createMenuEventItem('onMenuOpenPdf', t('menu.openFile'), getReaderCommandMenuIcon('open-file'), {
            shortcut: shortcutLabels.value.openFile,
        }),
        createSubmenu(t('menu.openRecent'), 'i-ph-clock', buildOpenRecentItems()),
        createMenuEventItem('onMenuSave', saveLabel ?? t('menu.save'), getReaderCommandMenuIcon('save'), {
            disabled: writeBlocked || !canSave || isDjvuMode,
            shortcut: shortcutLabels.value.save,
        }),
        ...sharePdfItems(sharePdfState),
        createMenuEventItem('onMenuRepairSave', t('menu.repairAndSave'), 'i-ph-magic-wand', {
            disabled: writeBlocked || !canRepairSave || isDjvuMode,
        }),
        createMenuEventItem('onMenuOptimizePdfForInteraction', t('menu.optimizePdfForInteraction'), 'i-ph-gauge', {
            disabled: writeBlocked || !canOptimizePdf || isDjvuMode,
        }),
        createMenuEventItem('onMenuSaveAs', t('menu.saveAs'), getReaderCommandMenuIcon('save-as'), {
            disabled: writeBlocked || !canSaveAs,
            shortcut: shortcutLabels.value.saveAs,
        }),
        createMenuEventItem('onMenuPrint', t('menu.print'), getReaderCommandMenuIcon('print'), {
            disabled: isPrintCommandDisabled.value,
            shortcut: shortcutLabels.value.print,
        }),
        createMenuEventItem('onMenuPrintCurrentPage', t('menu.printCurrentPage'), undefined, {
            disabled: isPrintCommandDisabled.value,
            slot: 'print-current-page',
        }),
        { type: 'separator' },
        {
            label: t('menu.combineFiles'),
            icon: 'i-ph-stack-plus',
            onSelect: () => {
                emit('combine-files');
                close();
            },
        },
        { type: 'separator' },
        // Desktop's File > Export submenu.
        createSubmenu(t('menu.export'), 'i-ph-export', [
            createMenuEventItem(
                'onMenuExportDocx',
                isExportingDocx ? t('ocr.cancel') : t('menu.exportDocx'),
                isExportingDocx ? 'i-ph-stop' : getReaderCommandMenuIcon('export-docx'),
                {
                    disabled: isExportDocxCommandDisabled.value,
                    shortcut: shortcutLabels.value.exportDocx,
                },
            ),
            createMenuEventItem('onMenuExportImages', t('menu.exportImages'), 'i-ph-image', { disabled: !hasExportableRasterSource.value }),
            createMenuEventItem('onMenuExportMultiPageTiff', t('menu.exportMultiPageTiff'), 'i-ph-images', {
                disabled: !hasExportableRasterSource.value,
            }),
        ]),
    ];
    if (isDjvuMode) {
        items.push(
            { type: 'separator' },
            {
                label: t('menu.convertToPdf'),
                icon: 'i-ph-arrows-clockwise',
                disabled: documentBusy === true,
                onSelect: () => {
                    emit('convert-to-pdf');
                    close();
                },
            },
        );
    }
    items.push(
        { type: 'separator' },
        createMenuEventItem('onMenuNewTab', t('menu.newTab'), 'i-ph-plus'),
        createMenuEventItem('onMenuCloseTab', t('menu.closeTab'), 'i-ph-x', { disabled: menuState.value?.canCloseTab !== true }),
    );
    return items;
}

function buildEditItems(): TToolbarAppMenuItem[] {
    const editDisabled = !hasInteractiveDocument.value || isDjvuMode;
    const historyDisabled = editDisabled || isAnySaving || isHistoryBusy;
    return [
        { type: 'separator' },
        {
            type: 'label',
            label: t('menu.edit'),
        },
        createMenuEventItem('onMenuUndo', t('menu.undo'), getReaderCommandMenuIcon('undo'), {
            disabled: historyDisabled || !canUndo,
            shortcut: shortcutLabels.value.undo,
        }),
        createMenuEventItem('onMenuRedo', t('menu.redo'), getReaderCommandMenuIcon('redo'), {
            disabled: historyDisabled || !canRedo,
            shortcut: shortcutLabels.value.redo,
        }),
        { type: 'separator' },
        ...buildTextEditItems(),
        createMenuEventItem('onMenuFind', t('menu.find'), 'i-ph-magnifying-glass', {
            disabled: !hasInteractiveDocument.value,
            shortcut: shortcutLabels.value.search,
        }),
        { type: 'separator' },
        createMenuEventItem('onMenuInsertImageFromFile', t('menu.insertImageFromFile'), 'i-ph-image', { disabled: editDisabled }),
        createMenuEventItem('onMenuPasteImageFromClipboard', t('menu.pasteImageFromClipboard'), 'i-ph-clipboard-text', {
            disabled: editDisabled,
        }),
        { type: 'separator' },
    ];
}

function buildTextEditItems(): TToolbarAppMenuItem[] {
    const state = textEditState();
    const item = (label: string, icon: string, shortcut: string, disabled: boolean, onSelect: () => void) => ({
        label,
        icon,
        disabled,
        shortcut,
        onSelect,
    });
    return [
        item(t('menu.cut'), 'i-ph-scissors', shortcutLabels.value.cut, !state.canCut, () => runNativeTextEdit('cut')),
        item(t('menu.copy'), 'i-ph-copy', shortcutLabels.value.copy, !state.canCopy, () => runNativeTextEdit('copy')),
        item(t('menu.paste'), 'i-ph-clipboard-text', shortcutLabels.value.paste, !state.canPaste, pasteText),
        item(t('menu.selectAll'), 'i-ph-selection-all', shortcutLabels.value.selectAll, false, selectAllText),
    ];
}

function buildOpenRecentItems(): TToolbarAppMenuItem[] {
    if (recentFiles.value.length === 0) {
        return [
            {
                label: t('menu.noRecentFiles'),
                disabled: true,
                onSelect: () => {},
            },
        ];
    }

    return [
        ...recentFiles.value.map((file) => createMenuEventItem('onMenuOpenRecentFile', file.fileName, undefined, {}, file.originalPath)),
        { type: 'separator' },
        createMenuEventItem('onMenuClearRecentFiles', t('menu.clearRecentFiles')),
    ];
}

// Desktop's Pages menu, with its availability rules.
function buildPagesItems(): TToolbarAppMenuItem[] {
    const state = menuState.value;
    const selectedPageCount = state?.selectedPageCount ?? 0;
    const canOperateOnSelection = (state?.canMutatePages ?? state?.hasDocument ?? false) && selectedPageCount > 0;
    return [
        createMenuEventItem('onMenuDeletePages', t('menu.deleteSelectedPages'), 'i-ph-trash', {
            disabled: !canOperateOnSelection || selectedPageCount >= (state?.totalPages ?? 0),
        }),
        createMenuEventItem('onMenuExtractPages', t('menu.extractSelectedPages'), 'i-ph-export', { disabled: !canOperateOnSelection }),
        { type: 'separator' },
        createMenuEventItem('onMenuRotateCw', t('menu.rotateClockwise'), 'i-ph-arrow-clockwise', { disabled: !canOperateOnSelection }),
        createMenuEventItem('onMenuRotateCcw', t('menu.rotateCounterclockwise'), 'i-ph-arrow-counter-clockwise', {
            disabled: !canOperateOnSelection,
        }),
        { type: 'separator' },
        createMenuEventItem('onMenuInsertPages', t('menu.insertPages'), 'i-ph-file-plus', {
            disabled: !(state?.canMutatePages ?? state?.hasDocument ?? false),
        }),
    ];
}

// Desktop's View menu, with its availability rules. The Assistant entry is
// left out: the assistant panel is desktop-only.
function buildViewItems(): TToolbarAppMenuItem[] {
    const state = menuState.value;
    const hasDocument = state?.hasDocument ?? false;
    const disabled = !(state?.interactive ?? hasDocument);
    const items: TToolbarAppMenuItem[] = [
        createMenuEventItem('onMenuZoomIn', t('menu.zoomIn'), 'i-ph-plus', {
            disabled,
            shortcut: shortcutLabels.value.zoomIn,
        }),
        createMenuEventItem('onMenuZoomOut', t('menu.zoomOut'), 'i-ph-minus', {
            disabled,
            shortcut: shortcutLabels.value.zoomOut,
        }),
        { type: 'separator' },
        createMenuEventItem('onMenuActualSize', t('menu.actualSize'), 'i-ph-frame-corners', {
            disabled,
            shortcut: shortcutLabels.value.actualSize,
            checked: state?.isActualSizeActive === true,
        }),
        createMenuEventItem('onMenuFitWidth', t('menu.fitWidth'), getReaderCommandMenuIcon('fit-width'), {
            disabled,
            shortcut: shortcutLabels.value.fitWidth,
            checked: state?.isFitWidthActive === true,
        }),
        createMenuEventItem('onMenuFitHeight', t('menu.fitHeight'), getReaderCommandMenuIcon('fit-height'), {
            disabled,
            shortcut: shortcutLabels.value.fitHeight,
            checked: state?.isFitHeightActive === true,
        }),
    ];
    if (state?.supportsContinuousScroll ?? state?.canContinuousScroll) {
        items.push(
            { type: 'separator' },
            createMenuEventItem('onMenuToggleContinuousScroll', t('zoom.continuousScroll'), getReaderCommandMenuIcon('continuous-scroll'), {
                disabled: disabled || state?.canContinuousScroll !== true,
                checked: state?.continuousScroll === true,
            }),
        );
    }
    if (state?.supportsTextReview) {
        items.push(
            { type: 'separator' },
            createMenuEventItem('onMenuToggleTextReview', t('textReview.title'), getReaderCommandMenuIcon('toggle-text-review'), {
                disabled,
                checked: state.showTextReview === true,
            }),
        );
    }
    if (state?.supportsViewMode ?? hasDocument) {
        const viewMode = state?.viewMode ?? 'single';
        items.push(
            { type: 'separator' },
            createMenuEventItem('onMenuViewModeSingle', t('menu.singlePage'), 'i-ph-file', {
                disabled,
                checked: viewMode === 'single',
            }),
            createMenuEventItem('onMenuViewModeFacing', t('menu.facingPages'), 'i-ph-book-open', {
                disabled,
                checked: viewMode === 'facing',
            }),
            createMenuEventItem('onMenuViewModeFacingFirstSingle', t('menu.facingWithFirstSingle'), undefined, {
                disabled,
                checked: viewMode === 'facing-first-single',
                slot: 'facing-first-single',
            }),
        );
    }
    if (state?.supportsViewRotation ?? hasDocument) {
        items.push(
            { type: 'separator' },
            createMenuEventItem('onMenuViewRotationCw', t('menu.rotateViewClockwise'), 'i-ph-arrow-clockwise', { disabled }),
            createMenuEventItem('onMenuViewRotationCcw', t('menu.rotateViewCounterclockwise'), 'i-ph-arrow-counter-clockwise', {
                disabled,
            }),
        );
    }
    items.push(
        { type: 'separator' },
        createMenuEventItem('onMenuNavigateBack', t('menu.navigateBack'), getReaderCommandMenuIcon('navigate-back'), {
            disabled: disabled || state?.canNavigateBack !== true,
        }),
        createMenuEventItem('onMenuNavigateForward', t('menu.navigateForward'), getReaderCommandMenuIcon('navigate-forward'), {
            disabled: disabled || state?.canNavigateForward !== true,
        }),
    );
    const paneDisabled = state?.canCreatePane === false;
    items.push(
        { type: 'separator' },
        createMenuEventItem(
            'onMenuSplitEditor',
            t('menu.newPaneRight'),
            'i-ph-square-split-horizontal',
            {
                disabled: paneDisabled,
                shortcut: shortcutLabels.value.newPaneRight,
            },
            'right',
        ),
        createMenuEventItem('onMenuSplitEditor', t('menu.newPaneDown'), 'i-ph-square-split-vertical', { disabled: paneDisabled }, 'down'),
    );
    return items;
}

function close() {
    emit('update:open', false);
}

function createSubmenu(label: string, icon: string, children: TToolbarAppMenuItem[]): IToolbarAppMenuSubmenuItem {
    return {
        label,
        icon,
        children,
    };
}

function getCompactTab(item: TToolbarAppMenuItem) {
    return 'compactTab' in item && item.compactTab ? { ...item.compactTab, label: item.label } : undefined;
}

function closeCompactTab(item: TToolbarAppMenuItem) {
    const target = getCompactTab(item);
    if (target) {
        emit('close-tab', target.paneId, target.tabId);
    }
}

function hasMenuChildren(item: unknown) {
    return (
        typeof item === 'object' &&
        item !== null &&
        ('children' in item || ('isSubmenuTrigger' in item && (item as { isSubmenuTrigger?: boolean }).isSubmenuTrigger === true))
    );
}

function getMenuShortcut(item: unknown) {
    if (typeof item !== 'object' || item === null || !('shortcut' in item)) {
        return '';
    }
    return typeof item.shortcut === 'string' ? item.shortcut : '';
}
</script>

<style lang="scss" scoped>
:global(.app-menu) {
    z-index: var(--app-z-menu);
    min-width: min(var(--app-toolbar-app-menu-min-width), var(--app-floating-panel-viewport-width));
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    :global(html[data-shell-runtime='browser'] .app-menu.toolbar-menu-panel) {
        inline-size: min(20rem, var(--app-floating-panel-viewport-width));
        max-block-size: var(--reka-dropdown-menu-content-available-height);
        overflow-y: auto;
    }

    :global(.app-menu .app-menu-label) {
        @include app.truncate-single-line;
    }
}

:global(.app-menu-submenu-icon) {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex-shrink: 0;
    color: var(--ui-text-muted);
}

/* A version's build suffix is a commit hash, which uppercase would misquote. */
:global(.app-menu-version) {
    text-transform: none;
    letter-spacing: normal;
}

.app-menu-bar {
    display: inline-flex;
    align-items: center;
    gap: var(--app-toolbar-group-gap);
    height: var(--toolbar-control-height, var(--app-toolbar-control-size));
}

.app-menu-trigger {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-sm);
    min-width: 0;
    max-width: min(var(--app-toolbar-app-menu-trigger-max-width), var(--app-toolbar-app-menu-trigger-max-viewport-width));
    height: var(--toolbar-control-height, var(--app-toolbar-control-size));
    padding: 0 var(--app-space-3xl) 0 var(--app-toolbar-control-padding-x);
    border: 1px solid transparent;
    border-radius: var(--app-toolbar-button-radius);
    background: transparent;
    color: var(--app-toolbar-menu-trigger-fg);
    font: inherit;
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-medium);
    cursor: pointer;

    @include transition-properties($ease-standard, background-color, border-color, color, box-shadow);
}

.app-menu-trigger-label {
    min-width: 0;

    @include app.truncate-single-line;
}

.app-menu-trigger-icon {
    display: none;
}

/* A tap leaves :hover on a touch screen until the next tap elsewhere. */
@media (hover: hover) {
    .app-menu-trigger:hover {
        background: var(--app-toolbar-control-hover-bg);
        border-color: var(--app-toolbar-control-hover-border);
        color: var(--ui-text);
    }
}

.app-menu-trigger.is-open {
    background: var(--app-toolbar-control-hover-bg);
    border-color: var(--app-toolbar-control-hover-border);
    color: var(--ui-text);
}

.app-menu-trigger.is-open {
    background: var(--app-toolbar-control-active-bg);
    border-color: var(--app-toolbar-control-active-border);
}

@media (hover: hover) {
    .app-menu-trigger.is-open:hover {
        background: var(--app-toolbar-control-active-hover-bg);
        border-color: var(--app-toolbar-control-active-hover-border);
    }
}

.app-menu-trigger:focus-visible {
    @include app.focus-ring-inset;
}

.app-menu-trigger-chevron {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex-shrink: 0;
    color: var(--ui-text-muted);
    transition: transform $ease-standard;
}

.app-menu-trigger.is-open .app-menu-trigger-chevron {
    transform: rotate(180deg);
}

@container (max-width: 520px) {
    .app-menu-trigger {
        width: var(--toolbar-control-height, var(--app-toolbar-control-size));
        padding: 0;
        justify-content: center;
    }

    .app-menu-trigger-icon {
        display: inline-block;
        width: var(--app-toolbar-icon-size);
        height: var(--app-toolbar-icon-size);
    }

    .app-menu-trigger-label,
    .app-menu-trigger-chevron {
        display: none;
    }
}

.app-menu-trigger {
    @include app.compact-browser {
        position: relative;
        justify-content: center;
        min-inline-size: var(--app-compact-touch-target);
        inline-size: var(--app-compact-touch-target);
        block-size: var(--app-compact-touch-target);
        padding: 0;
    }
}

.app-menu-trigger-icon {
    @include app.compact-browser {
        display: inline-block;
        inline-size: var(--app-compact-topbar-icon-size);
        block-size: var(--app-compact-topbar-icon-size);
    }
}

.app-menu-trigger-label,
.app-menu-trigger-chevron {
    @include app.compact-browser {
        display: none;
    }
}

/* Material's badge: a count on the icon's corner rather than a second item beside
   it. It grows with the top bar's icons; the WebView's 8px minimum font and its
   zoom of px line heights rule out a fixed-size digit, so the digit is centred. */
.compact-tab-count {
    position: absolute;
    inset-block-start: var(--app-space-sm);
    inset-inline-end: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    min-inline-size: calc(var(--app-compact-badge-size) * var(--app-chrome-zoom));
    block-size: calc(var(--app-compact-badge-size) * var(--app-chrome-zoom));
    border-radius: var(--app-radius-full);
    padding-inline: var(--app-space-xs);
    background: var(--ui-primary);
    color: var(--ui-bg);
    font-size: max(8px, calc(var(--app-text-size-micro) / var(--app-text-zoom, 1)));
    font-weight: var(--app-font-weight-semibold);
    line-height: 1;
    font-variant-numeric: tabular-nums;
}

.compact-tab-close {
    display: grid;
    place-items: center;
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
}

.compact-tab-close:focus-visible {
    @include app.focus-ring-inset;
}
</style>
