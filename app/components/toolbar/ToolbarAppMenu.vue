<template>
    <Teleport
        defer
        v-if="isBrowserRuntime"
        to="#editor-global-menubar-host"
        :disabled="!showMenubar"
    >
        <nav
            :class="{ 'app-menu-bar--wide': showMenubar }"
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
                :aria-label="t('toolbar.appMenu')"
                :aria-description="compactTabCount >= 2 ? t('mobile.openTabCount', { count: compactTabCount }) : undefined"
                aria-haspopup="dialog"
                :aria-expanded="menuOpen"
                @pointerdown.capture="captureTextEditSource()"
                @mousedown.prevent
                @click="openCompactMenu"
            >
                <AppIcon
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
                <AppIcon
                    name="i-ph-caret-down"
                    class="app-menu-trigger-chevron"
                />
            </button>
            <template v-else>
                <AppDropdownMenu
                    v-for="section in menuSections"
                    :key="section.id"
                    :open="menuOpen && activeSection === section.id"
                    :modal="false"
                    :items="section.items"
                    :content="menuContentOptions"
                    :portal="isPortalMounted ? menuPortalSelector : 'body'"
                    content-class="app-menu toolbar-menu-panel toolbar-menu-panel--sectioned"
                    @update:open="updateSection(section.id, $event)"
                >
                    <button
                        type="button"
                        data-text-edit-menu
                        :class="['app-menu-trigger', { 'is-open': menuOpen && activeSection === section.id }]"
                        :aria-label="section.label"
                        aria-haspopup="menu"
                        :aria-expanded="menuOpen && activeSection === section.id"
                        @pointerdown.capture="captureTextEditSource()"
                        @mousedown.prevent
                        @keydown.left.prevent="moveTrigger($event, -1)"
                        @keydown.right.prevent="moveTrigger($event, 1)"
                    >
                        <AppIcon
                            v-if="!showMenubar"
                            name="i-ph-list"
                            class="app-menu-trigger-icon"
                        />
                        <span class="app-menu-trigger-label">{{ section.label }}</span>
                        <AppIcon
                            name="i-ph-caret-down"
                            class="app-menu-trigger-chevron"
                        />
                    </button>

                    <template #print-current-page-leading>
                        <PrintCurrentPageIcon class="app-menu-icon toolbar-menu-icon" />
                    </template>

                    <template #facing-first-single-leading>
                        <span class="app-menu-icon toolbar-menu-icon toolbar-menu-icon--facing-first-single">
                            <AppIcon
                                name="i-ph-book-open"
                                class="toolbar-menu-icon"
                            />
                            <span
                                class="toolbar-menu-icon-badge"
                                aria-hidden="true"
                                >1</span
                            >
                        </span>
                    </template>

                    <template #item-trailing="{ item }">
                        <AppIcon
                            v-if="hasMenuChildren(item)"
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
                </AppDropdownMenu>
                <ToolbarButton
                    v-if="showMenubar"
                    class="app-menu-settings"
                    :icon="getReaderCommandToolbarIcon('settings')"
                    :tooltip="t('toolbar.settings')"
                    @click="emit('open-settings')"
                />
            </template>
            <CompactTaskMenu
                v-if="isCompactViewport"
                v-model:open="menuOpen"
                :title="showRecent ? t('menu.openRecent') : t('toolbar.appMenu')"
                :items="appMenuItems"
                :close-tab-label="t('menu.closeTab')"
                :can-go-back="showRecent"
                @back="showRecent = false"
                @close-tab="emit('close-tab', $event.paneId, $event.tabId)"
            />
        </nav>
    </Teleport>
</template>

<script setup lang="ts">
import ToolbarButton from '@app/components/ToolbarButton.vue';
import CompactTaskMenu from '@app/components/toolbar/CompactTaskMenu.vue';
import { useBackDismissal } from '@app/composables/androidBackStack';
import { useEventListener } from '@vueuse/core';
import { useManagedLibrary } from '@app/composables/useManagedLibrary';
import { useShortcutLabels } from '@app/constants/shortcuts';
import PrintCurrentPageIcon from '@app/components/icons/PrintCurrentPageIcon.vue';
import { isReaderPrintCommandDisabled } from '@app/utils/isReaderPrintCommandDisabled';
import { useRuntimeEnvironment } from '@app/composables/useRuntimeEnvironment';
import { getReaderCommandMenuIcon, getReaderCommandToolbarIcon } from '@app/utils/readerCommandIcons';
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
    wide: boolean;
    fullscreenSupported: boolean;
    isCapturingRegion: boolean;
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
    compactAppCommands: IBrowserMenuCommandItem[];
}

const {
    wide,
    fullscreenSupported,
    isCapturingRegion,
    compactTabGroups = [],
    compactAppCommands,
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
    'open-settings': [];
    'toggle-fullscreen': [];
    'combine-files': [];
    'convert-to-pdf': [];
    'activate-tab': [paneId: string, tabId: string];
    'close-tab': [paneId: string, tabId: string];
    'new-tab': [];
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
    align: 'end' as const,
    sideOffset: 5,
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
const menuOpen = computed({
    get: () => open,
    set: (open: boolean) => emit('update:open', open),
});
const { isCompactViewport } = useCompactViewport();
const showRecent = ref(false);
function openCompactMenu(event: MouseEvent) {
    if (event.currentTarget instanceof HTMLElement) {
        event.currentTarget.focus({ preventScroll: true });
    }
    menuOpen.value = true;
}

function closeRecent() {
    showRecent.value = false;
}
useBackDismissal(() => menuOpen.value && isCompactViewport.value && showRecent.value, closeRecent);

watch([menuOpen, isCompactViewport], ([isOpen, isCompact]) => {
    if (!isOpen || !isCompact) {
        closeRecent();
    }
});

const showMenubar = computed(() => wide && !isCompactViewport.value);
const activeSection = ref('file');
function updateSection(id: string, value: boolean) {
    if (value) {
        activeSection.value = id;
        menuOpen.value = true;
    } else if (activeSection.value === id) {
        close();
    }
}
function moveTrigger(event: KeyboardEvent, step: number) {
    if (!(event.currentTarget instanceof HTMLElement)) {
        return;
    }
    const buttons = Array.from(event.currentTarget.parentElement?.querySelectorAll<HTMLButtonElement>('.app-menu-trigger') ?? []);
    const index = buttons.findIndex((button) => button === event.currentTarget);
    buttons[(index + step + buttons.length) % buttons.length]?.focus();
}
watch([showMenubar, isCompactViewport], close);

interface IMenuSection {
    id: string;
    label: string;
    icon: string;
    items: TToolbarAppMenuItem[];
}

const menuSections = computed<IMenuSection[]>(() => {
    const sections: IMenuSection[] = [
        { id: 'file', label: t('menu.file'), icon: 'i-ph-file', items: buildFileItems() },
        { id: 'edit', label: t('menu.edit'), icon: 'i-ph-pencil-simple-line', items: buildEditItems() },
        { id: 'pages', label: t('menu.pages'), icon: 'i-ph-files', items: buildPagesItems() },
        { id: 'view', label: t('menu.view'), icon: 'i-ph-eye', items: buildViewItems() },
        {
            id: 'help',
            label: t('menu.help'),
            icon: 'i-ph-question',
            items: [
                {
                    label: t('menu.acknowledgements'),
                    icon: 'i-ph-info',
                    onSelect: () => {
                        close();
                        void navigateTo('/about');
                    },
                },
                { type: 'separator' },
                { type: 'label', label: t('about.version', { version: appVersion }), class: 'app-menu-version' },
            ],
        },
    ];
    if (showMenubar.value) {
        return sections;
    }
    return [
        {
            id: 'menu',
            label: t('toolbar.appMenu'),
            icon: 'i-ph-list',
            items: [
                ...sections.map(({ label, icon, items }) => createSubmenu(label, icon, items)),
                { type: 'separator' },
                {
                    label: t('toolbar.settings'),
                    icon: getReaderCommandMenuIcon('settings'),
                    onSelect: () => {
                        close();
                        emit('open-settings');
                    },
                },
            ],
        },
    ];
});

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
    // A long list of open documents must not bury app preferences and updates.
    compactAppCommands,
    [{ type: 'label', label: t('mobile.documents') }],
    ...compactTabGroups.map((group, index): TToolbarAppMenuItem[] => [
        ...(compactTabGroups.length > 1 ? [{ type: 'label' as const, label: t('mobile.paneGroup', { index: index + 1 }) }] : []),
        ...group.rows.map((row): IBrowserMenuCommandItem => ({
            label: row.label,
            ...(row.isActive ? { class: 'is-active', isCurrent: true } : {}),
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
        {
            label: t('menu.openRecent'),
            icon: 'i-ph-clock',
            submenuId: 'open-recent',
            onSelect: (event?: Event) => {
                event?.preventDefault();
                showRecent.value = true;
            },
        },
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

const appMenuItems = computed((): TToolbarAppMenuItem[][] => {
    return showRecent.value ? [buildOpenRecentItems()] : compactRootGroups.value;
});
useMenuFocusPreservation(
    () => menuOpen.value,
    () => menuSections.value,
    '.app-menu.toolbar-menu-panel',
);

function buildFileItems(): TToolbarAppMenuItem[] {
    const writeBlocked = !hasInteractiveDocument.value || isAnySaving || isHistoryBusy;
    const items: TToolbarAppMenuItem[] = [
        ...libraryItems(),
        createMenuEventItem('onMenuOpenPdf', t('menu.openFile'), getReaderCommandMenuIcon('open-file'), {
            shortcut: shortcutLabels.value.openFile,
        }),
        createSubmenu(t('menu.openRecent'), 'i-ph-clock', buildOpenRecentItems()),
        { type: 'separator' },
        createMenuEventItem('onMenuSave', saveLabel ?? t('menu.save'), getReaderCommandMenuIcon('save'), {
            disabled: writeBlocked || !canSave || isDjvuMode,
            shortcut: shortcutLabels.value.save,
        }),
        createMenuEventItem('onMenuSaveAs', t('menu.saveAs'), getReaderCommandMenuIcon('save-as'), {
            disabled: writeBlocked || !canSaveAs,
            shortcut: shortcutLabels.value.saveAs,
        }),
        ...sharePdfItems(sharePdfState),
        createMenuEventItem('onMenuPrint', t('menu.print'), getReaderCommandMenuIcon('print'), {
            disabled: isPrintCommandDisabled.value,
            shortcut: shortcutLabels.value.print,
        }),
        createMenuEventItem('onMenuPrintCurrentPage', t('menu.printCurrentPage'), undefined, {
            disabled: isPrintCommandDisabled.value,
            slot: 'print-current-page',
        }),
        { type: 'separator' },
        createMenuEventItem(
            'onMenuExportDocx',
            isExportingDocx ? t('toolbar.cancelDocxExport') : t('menu.exportDocx'),
            isExportingDocx ? 'i-ph-stop' : getReaderCommandMenuIcon('export-docx'),
            { disabled: isExportDocxCommandDisabled.value, shortcut: shortcutLabels.value.exportDocx },
        ),
        createSubmenu(t('menu.exportRaster'), 'i-ph-images', [
            createMenuEventItem('onMenuExportImages', t('menu.exportImages'), 'i-ph-image', { disabled: !hasExportableRasterSource.value }),
            createMenuEventItem('onMenuExportMultiPageTiff', t('menu.exportMultiPageTiff'), 'i-ph-images', {
                disabled: !hasExportableRasterSource.value,
            }),
        ]),
        {
            label: t('menu.combineFiles'),
            icon: 'i-ph-stack-plus',
            onSelect: () => {
                emit('combine-files');
                close();
            },
        },
        createSubmenu(t('menu.pdfMaintenance'), 'i-ph-gauge', [
            createMenuEventItem('onMenuRepairSave', t('menu.repairAndSave'), 'i-ph-magic-wand', {
                disabled: writeBlocked || !canRepairSave || isDjvuMode,
            }),
            createMenuEventItem('onMenuOptimizePdfForInteraction', t('menu.optimizePdfForInteraction'), 'i-ph-gauge', {
                disabled: writeBlocked || !canOptimizePdf || isDjvuMode,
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
    const disabled = !(state?.canMutatePages ?? state?.hasDocument ?? false);
    return [
        createMenuEventItem('onMenuInsertPages', t('menu.insertPages'), 'i-ph-file-plus', { disabled }),
        createMenuEventItem('onMenuRotateCw', t('menu.rotateClockwise'), 'i-ph-arrow-clockwise', { disabled: !canOperateOnSelection }),
        createMenuEventItem('onMenuRotateCcw', t('menu.rotateCounterclockwise'), 'i-ph-arrow-counter-clockwise', {
            disabled: !canOperateOnSelection,
        }),
        createMenuEventItem('onMenuCrop', t('toolbar.crop'), getReaderCommandMenuIcon('crop'), { disabled }),
        createMenuEventItem('onMenuNumberPages', t('pageNumbering.numberPages'), 'i-ph-hash', { disabled }),
        { type: 'separator' },
        createMenuEventItem('onMenuExtractPages', t('menu.extractSelectedPages'), 'i-ph-export', { disabled: !canOperateOnSelection }),
        { type: 'separator' },
        createMenuEventItem('onMenuDeletePages', t('menu.deleteSelectedPages'), 'i-ph-trash', {
            disabled: !canOperateOnSelection || selectedPageCount >= (state?.totalPages ?? 0),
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
        createMenuEventItem('onMenuToggleMaximizePane', t('menu.maximizePane'), 'i-ph-corners-out', {
            disabled: state?.canMaximizePane !== true,
            checked: state?.isPaneMaximized === true,
            shortcut: shortcutLabels.value.toggleMaximizePane,
        }),
        { type: 'separator' },
        createMenuEventItem('onMenuTogglePenTabletMode', t('annotations.penTabletMode'), 'i-ph-pen-nib', {
            checked: state?.penTabletMode === true,
            shortcut: shortcutLabels.value.togglePenTabletMode,
        }),
        createMenuEventItem('onMenuNewWhiteboard', t('menu.newWhiteboard'), 'i-ph-chalkboard-simple', {
            shortcut: shortcutLabels.value.newWhiteboard,
        }),
    );
    items.push(
        { type: 'separator' },
        createMenuEventItem('onMenuCaptureRegion', t('toolbar.captureRegion'), getReaderCommandMenuIcon('capture-region'), {
            disabled: disabled || isDjvuMode,
            checked: isCapturingRegion,
        }),
        {
            label: t('toolbar.fullscreen'),
            icon: getReaderCommandMenuIcon('fullscreen'),
            disabled: disabled || !fullscreenSupported,
            onSelect: () => {
                close();
                emit('toggle-fullscreen');
            },
        },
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

function hasMenuChildren(item: unknown) {
    return typeof item === 'object' && item !== null && ('children' in item || 'submenuId' in item);
}

function getMenuShortcut(item: unknown) {
    if (typeof item !== 'object' || item === null || !('shortcut' in item)) {
        return '';
    }
    return typeof item.shortcut === 'string' ? item.shortcut : '';
}
</script>

<style scoped>
:global(.app-menu) {
    z-index: var(--app-z-menu);
    min-width: min(var(--app-toolbar-app-menu-min-width), var(--app-floating-panel-viewport-width));
}

:global(html[data-shell-layout='compact'] .app-menu.toolbar-menu-panel) {
    inline-size: min(20rem, var(--app-floating-panel-viewport-width));
    max-block-size: var(--reka-dropdown-menu-content-available-height);
    overflow-y: auto;
}

:global(.app-menu .app-dropdown-item__label) {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

:global(.app-menu-submenu-icon) {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex-shrink: 0;
    color: var(--app-text-muted);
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
    transition:
        background-color var(--app-transition-standard),
        border-color var(--app-transition-standard),
        color var(--app-transition-standard),
        box-shadow var(--app-transition-standard);
}

.app-menu-trigger-label {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.app-menu-trigger-icon {
    display: none;
}

/* A tap leaves :hover on a touch screen until the next tap elsewhere. */
@media (hover: hover) {
    .app-menu-trigger:hover {
        background: var(--app-toolbar-control-hover-bg);
        border-color: var(--app-toolbar-control-hover-border);
        color: var(--app-text);
    }
}

.app-menu-trigger.is-open {
    color: var(--app-primary);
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
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);
}

.app-menu-trigger-chevron {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex-shrink: 0;
    color: var(--app-text-muted);
    transition: transform var(--app-transition-standard);
}

.app-menu-trigger.is-open .app-menu-trigger-chevron {
    transform: rotate(180deg);
}

@container (max-width: 520px) {
    .app-menu-bar:not(.app-menu-bar--wide) .app-menu-trigger {
        width: var(--toolbar-control-height, var(--app-toolbar-control-size));
        padding: 0;
        justify-content: center;
    }

    .app-menu-bar:not(.app-menu-bar--wide) .app-menu-trigger-icon {
        display: inline-block;
        width: var(--app-toolbar-icon-size);
        height: var(--app-toolbar-icon-size);
    }

    .app-menu-bar:not(.app-menu-bar--wide) .app-menu-trigger-label,
    .app-menu-bar:not(.app-menu-bar--wide) .app-menu-trigger-chevron {
        display: none;
    }
}

html[data-shell-layout='compact'] .app-menu-trigger {
    position: relative;
    justify-content: center;
    min-inline-size: var(--app-compact-touch-target);
    inline-size: var(--app-compact-touch-target);
    block-size: var(--app-compact-touch-target);
    padding: 0;
}

html[data-shell-layout='compact'] .app-menu-trigger-icon {
    display: inline-block;
    inline-size: var(--app-compact-topbar-icon-size);
    block-size: var(--app-compact-topbar-icon-size);
}

html[data-shell-layout='compact'] .app-menu-trigger-label,
html[data-shell-layout='compact'] .app-menu-trigger-chevron {
    display: none;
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
    background: var(--app-primary);
    color: var(--app-bg);
    font-size: max(8px, calc(var(--app-text-size-micro) / var(--app-text-zoom, 1)));
    font-weight: var(--app-font-weight-semibold);
    line-height: 1;
    font-variant-numeric: tabular-nums;
}

.app-menu-bar--wide {
    gap: var(--app-space-3xs);
}

.app-menu-bar--wide .app-menu-trigger {
    padding-inline: var(--app-space-3xl);
    gap: var(--app-space-md);
}

.app-menu-settings {
    margin-inline-start: var(--app-space-3xl);
}

@media (forced-colors: active) {
    .app-menu-trigger:focus-visible {
        outline: var(--app-hairline-height) solid Highlight;
    }
}
</style>
