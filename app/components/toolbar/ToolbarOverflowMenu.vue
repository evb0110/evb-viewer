<template>
    <!-- The button itself is the menu's trigger, so closing returns focus to it. -->
    <span class="toolbar-popover-trigger">
        <AppTooltip
            :text="t('toolbar.moreTools')"
            :delay-duration="1200"
        >
            <UDropdownMenu
                v-model:open="isOpen"
                :items="overflowMenuItems"
                :content="contentOptions"
                :ui="overflowMenuUi"
                portal="body"
            >
                <UButton
                    :icon="triggerIcon"
                    variant="ghost"
                    color="neutral"
                    class="toolbar-icon-button"
                    :aria-label="t('toolbar.moreTools')"
                    aria-haspopup="menu"
                    :aria-expanded="hasOverflowMenuCommands ? isOpen : false"
                    :disabled="!hasOverflowMenuCommands"
                />

                <template #print-current-page-leading>
                    <UIcon
                        v-if="isPreparingCurrentPagePrint"
                        name="i-ph-circle-notch"
                        class="overflow-menu-icon toolbar-menu-icon animate-spin motion-reduce:animate-none"
                    />
                    <PrintCurrentPageIcon
                        v-else
                        class="overflow-menu-icon toolbar-menu-icon"
                    />
                </template>

                <template #facing-first-single-leading>
                    <span class="overflow-menu-icon toolbar-menu-icon--facing-first-single">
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

                <template #scan-cleanup-leading>
                    <span class="overflow-menu-icon overflow-menu-scan-cleanup-icon">
                        <ScanCleanupScissorsIcon class="size-[var(--app-toolbar-icon-size)]" />
                        <span
                            v-if="scanCleanupRunning"
                            class="overflow-menu-running-dot"
                            aria-hidden="true"
                        />
                    </span>
                </template>

                <template #item-trailing="{item}">
                    <UIcon
                        v-if="isOverflowMenuItemChecked(item)"
                        name="i-ph-check"
                        class="overflow-menu-check"
                    />
                </template>
            </UDropdownMenu>
        </AppTooltip>
    </span>
</template>

<script setup lang="ts">
import type {TPdfViewMode} from '@contracts/shared';
import PrintCurrentPageIcon from '@app/components/icons/PrintCurrentPageIcon.vue';
import {ScanCleanupScissorsIcon} from '@app/modules/scan-cleanup/public/runtime';
import {isReaderPrintCommandDisabled} from '@app/utils/isReaderPrintCommandDisabled';
import {
    isReaderCommandInMenu,
    isReaderCommandInline,
    type TReaderCommandId,
    type IReaderCommandSurface,
} from '@app/utils/readerCommandSurface';
import {getReaderCommandMenuIcon} from '@app/utils/readerCommandIcons';
import {useRuntimeEnvironment} from '@app/composables/useRuntimeEnvironment';
import {keepMenuFocusWhenItemsChange, keepMovedFocus} from '@app/utils/menuFocus';

const {t} = useTypedI18n();

type TToolbarOverflowMenuCommand =
    | 'open-file'
    | 'save'
    | 'save-as'
    | 'print'
    | 'undo'
    | 'redo'
    | 'navigate-back'
    | 'navigate-forward'
    | 'open-ocr'
    | 'open-scan-cleanup'
    | 'export-docx'
    | 'toggle-assistant'
    | 'toggle-sidebar'
    | 'fit-width'
    | 'fit-height'
    | 'enable-drag'
    | 'disable-drag'
    | 'toggle-continuous-scroll'
    | 'capture-region'
    | 'crop'
    | 'quick-note'
    | 'toggle-fullscreen'
    | 'open-settings'
    | 'combine-files'
    | 'print-current-page'
    | 'convert-to-pdf';

type TToolbarOverflowMenuItem =
    | {
          type: 'label';
          label: string;
      }
    | IToolbarOverflowMenuCommandItem;

interface IToolbarOverflowMenuCommandItem {
    label: string;
    icon?: string;
    slot?: string;
    disabled?: boolean;
    checked?: boolean;
    class?: string;
    onSelect: () => void;
}

interface IProps {
    open: boolean;
    collapseTier: number;
    navigationHistoryCollapsed?: boolean;
    hasPdf: boolean;
    canToggleSidebar?: boolean;
    scanCleanupDisabled?: boolean;
    scanCleanupRunning?: boolean;
    scanCleanupLabel?: string;
    ocrDisabled?: boolean;
    canExportDocx?: boolean;
    isExportingDocx?: boolean;
    canUseAssistant?: boolean;
    assistantAvailable?: boolean;
    assistantOpen?: boolean;
    assistantLabel?: string;
    showSidebar: boolean;
    dragMode: boolean;
    continuousScroll: boolean;
    viewMode: TPdfViewMode;
    isDjvuMode: boolean;
    isFitWidthActive: boolean;
    isFitHeightActive: boolean;
    isCapturingRegion: boolean;
    isCropSelecting: boolean;
    isPlacingPageNote: boolean;
    documentBusy?: boolean;
    isFullscreen?: boolean;
    fullscreenSupported?: boolean;
    surface?: IReaderCommandSurface;
    triggerIcon: string;
    showDocumentSection?: boolean;
    canCombineFiles?: boolean;
    canPrint?: boolean;
    canSave?: boolean;
    canSaveAs?: boolean;
    canUndo?: boolean;
    canRedo?: boolean;
    canNavigateBack?: boolean;
    canNavigateForward?: boolean;
    canPrintCurrentPage?: boolean;
    canConvertToPdf?: boolean;
    canToggleContinuousScroll?: boolean;
    canUseViewModes?: boolean;
    isPreparingPrint?: boolean;
    isPreparingCurrentPagePrint?: boolean;
    isAnySaving?: boolean;
    isHistoryBusy?: boolean;
    isSaving?: boolean;
    isSavingAs?: boolean;
}

const {
    canCombineFiles,
    canConvertToPdf,
    canPrint = true,
    canSave = false,
    canSaveAs = false,
    canUndo = false,
    canRedo = false,
    canNavigateBack = false,
    canNavigateForward = false,
    canPrintCurrentPage,
    canToggleSidebar,
    canToggleContinuousScroll = true,
    canUseViewModes = true,
    scanCleanupDisabled = false,
    scanCleanupRunning = false,
    scanCleanupLabel = '',
    ocrDisabled = false,
    canExportDocx = false,
    isExportingDocx = false,
    canUseAssistant = false,
    assistantAvailable = false,
    assistantOpen = false,
    assistantLabel = '',
    collapseTier,
    navigationHistoryCollapsed = false,
    continuousScroll,
    documentBusy,
    dragMode,
    fullscreenSupported: fullscreenSupportedProp,
    hasPdf,
    isCapturingRegion,
    isCropSelecting,
    isDjvuMode,
    isFitHeightActive,
    isFitWidthActive,
    isFullscreen: isFullscreenProp,
    isPlacingPageNote,
    isPreparingCurrentPagePrint,
    isPreparingPrint,
    isAnySaving = false,
    isHistoryBusy = false,
    isSaving = false,
    isSavingAs = false,
    open,
    showDocumentSection,
    showSidebar,
    surface = undefined,
    viewMode,
} = defineProps<IProps>();

const emit = defineEmits<{
    'update:open': [value: boolean];
    'open-file': [];
    save: [];
    'save-as': [];
    print: [];
    undo: [];
    redo: [];
    'navigate-back': [];
    'navigate-forward': [];
    'open-ocr': [];
    'open-scan-cleanup': [];
    'export-docx': [];
    'toggle-assistant': [];
    'toggle-sidebar': [];
    'fit-width': [];
    'fit-height': [];
    'enable-drag': [];
    'disable-drag': [];
    'set-view-mode': [mode: TPdfViewMode];
    'toggle-continuous-scroll': [];
    'capture-region': [];
    crop: [];
    'quick-note': [];
    'toggle-fullscreen': [];
    'open-settings': [];
    'combine-files': [];
    'print-current-page': [];
    'convert-to-pdf': [];
}>();

const emitMenuCommand = {
    'open-file': () => emit('open-file'),
    save: () => emit('save'),
    'save-as': () => emit('save-as'),
    print: () => emit('print'),
    undo: () => emit('undo'),
    redo: () => emit('redo'),
    'navigate-back': () => emit('navigate-back'),
    'navigate-forward': () => emit('navigate-forward'),
    'open-ocr': () => emit('open-ocr'),
    'open-scan-cleanup': () => emit('open-scan-cleanup'),
    'export-docx': () => emit('export-docx'),
    'toggle-assistant': () => emit('toggle-assistant'),
    'toggle-sidebar': () => emit('toggle-sidebar'),
    'fit-width': () => emit('fit-width'),
    'fit-height': () => emit('fit-height'),
    'enable-drag': () => emit('enable-drag'),
    'disable-drag': () => emit('disable-drag'),
    'toggle-continuous-scroll': () => emit('toggle-continuous-scroll'),
    'capture-region': () => emit('capture-region'),
    crop: () => emit('crop'),
    'quick-note': () => emit('quick-note'),
    'toggle-fullscreen': () => emit('toggle-fullscreen'),
    'open-settings': () => emit('open-settings'),
    'combine-files': () => emit('combine-files'),
    'print-current-page': () => emit('print-current-page'),
    'convert-to-pdf': () => emit('convert-to-pdf'),
} satisfies Record<TToolbarOverflowMenuCommand, () => void>;

const isOpen = computed({
    get: () => open && hasOverflowMenuCommands.value,
    set: (value: boolean) => emit('update:open', value && hasOverflowMenuCommands.value),
});
const hasInteractiveDocument = computed(() => hasPdf && documentBusy !== true);
const isPrintCommandDisabled = computed(() =>
    isReaderPrintCommandDisabled({
        hasInteractiveDocument: hasInteractiveDocument.value,
        canPrint,
        isPreparingPrint: isPreparingPrint === true,
        isAnySaving,
        isHistoryBusy,
    }),
);
const isFullscreen = computed(() => isFullscreenProp === true);
const fullscreenSupported = computed(() => fullscreenSupportedProp !== false);
const contentOptions = {
    side: 'bottom' as const,
    align: 'end' as const,
    sideOffset: 8,
    collisionPadding: 8,
    positionStrategy: 'fixed' as const,
    updatePositionStrategy: 'always' as const,
    hideWhenDetached: true,
    onCloseAutoFocus: keepMovedFocus,
};
const overflowMenuUi = {
    content: 'overflow-menu toolbar-menu-panel',
    viewport: 'divide-y-0 p-1',
    group: 'overflow-menu-section toolbar-menu-section p-0',
    label: 'overflow-menu-section-header toolbar-menu-section-header',
    separator: 'overflow-menu-divider toolbar-menu-divider',
    item: 'overflow-menu-item toolbar-menu-item',
    itemLeadingIcon: 'overflow-menu-icon toolbar-menu-icon',
    itemLabel: 'overflow-menu-label toolbar-menu-label',
    itemTrailing: 'overflow-menu-trailing',
};

const hasRelocatedFileItems = computed(
    () => shouldShowRelocatedCommand('save') || shouldShowRelocatedCommand('save-as') || shouldShowRelocatedCommand('print'),
);
// The browser window's Menu holds the File and Edit commands; More tools does
// not repeat them there.
const {isBrowserRuntime} = useRuntimeEnvironment();
const hasDocumentItems = computed(
    () =>
        !isBrowserRuntime.value &&
        (shouldShowMenuCommand('open-file', 8) ||
            hasRelocatedFileItems.value ||
            (showDocumentSection === true && (canCombineFiles === true || canPrintCurrentPage === true || canConvertToPdf === true))),
);
const hasEditItems = computed(() => !isBrowserRuntime.value && (shouldShowRelocatedCommand('undo') || shouldShowRelocatedCommand('redo')));

const hasToolItems = computed(
    () =>
        shouldShowMenuCommand('capture-region', 3) ||
        shouldShowMenuCommand('crop', 3) ||
        shouldShowMenuCommand('quick-note', 4) ||
        shouldShowMenuCommand('scan-cleanup', 1) ||
        shouldShowMenuCommand('ocr', 1) ||
        shouldShowMenuCommand('export-docx', 1),
);

const hasViewItems = computed(
    () =>
        shouldShowNavigationHistoryCommand('navigate-back') ||
        shouldShowNavigationHistoryCommand('navigate-forward') ||
        shouldShowMenuCommand('toggle-sidebar', 8) ||
        shouldShowMenuCommand('view-mode', 2) ||
        shouldShowMenuCommand('fit-width', 2) ||
        shouldShowMenuCommand('fit-height', 2) ||
        shouldShowMenuCommand('continuous-scroll', 2) ||
        shouldShowMenuCommand('drag-mode', 4) ||
        shouldShowMenuCommand('text-select', 4) ||
        shouldShowMenuCommand('fullscreen', 8),
);

const hasShellItems = computed(() => (canUseAssistant && collapseTier >= 8) || shouldShowMenuCommand('settings', 8));

// The dropdown keys its groups and entries by position, so each section is a
// group of its own: one section's entries coming or going with the toolbar's
// width or the document never moves another section's.
const overflowMenuItems = computed(() => [
    createMenuSection(t('menu.file'), buildDocumentItems()),
    createMenuSection(t('menu.edit'), buildEditItems()),
    createMenuSection(t('toolbar.annotations'), buildToolItems()),
    createMenuSection(t('menu.view'), buildViewItems()),
    createMenuSection(t('toolbar.moreTools'), buildShellItems()),
]);
keepMenuFocusWhenItemsChange(
    () => isOpen.value,
    () => overflowMenuItems.value,
    '.overflow-menu.toolbar-menu-panel',
);
const hasOverflowMenuCommands = computed(() => overflowMenuItems.value.some((section) => section.length > 0));

watch(hasOverflowMenuCommands, (hasCommands) => {
    if (!hasCommands && open) {
        emit('update:open', false);
    }
});

function close() {
    isOpen.value = false;
}

function handleMenuCommand(command: TToolbarOverflowMenuCommand) {
    emitMenuCommand[command]();
    close();
}

function handleViewModeCommand(mode: TPdfViewMode) {
    emit('set-view-mode', mode);
    close();
}

function buildDocumentItems() {
    const items: IToolbarOverflowMenuCommandItem[] = [];

    if (!hasDocumentItems.value) {
        return items;
    }

    const saveDisabled = !hasInteractiveDocument.value || !canSave || isAnySaving || isHistoryBusy || isDjvuMode;
    const saveAsDisabled = !hasInteractiveDocument.value || !canSaveAs || isAnySaving || isHistoryBusy || isDjvuMode;

    if (shouldShowMenuCommand('open-file', 8)) {
        items.push(createReaderCommandItem('open-file', 'open-file', t('toolbar.openPdf')));
    }

    if (shouldShowRelocatedCommand('save')) {
        items.push(createReaderCommandItem('save', 'save', t('toolbar.save'), {disabled: saveDisabled || isSaving}));
    }

    if (shouldShowRelocatedCommand('save-as')) {
        items.push(createReaderCommandItem('save-as', 'save-as', t('toolbar.saveAs'), {disabled: saveAsDisabled || isSavingAs}));
    }

    if (shouldShowRelocatedCommand('print')) {
        items.push(createReaderCommandItem('print', 'print', t('toolbar.print'), {disabled: isPrintCommandDisabled.value}));
    }

    if (canCombineFiles === true) {
        items.push(createCommandItem('combine-files', t('menu.combineFiles'), 'i-ph-stack-plus'));
    }

    if (canPrintCurrentPage === true) {
        items.push(
            createCommandItem('print-current-page', t('menu.printCurrentPage'), undefined, {
                disabled: isPrintCommandDisabled.value,
                slot: 'print-current-page',
            }),
        );
    }

    if (canConvertToPdf === true) {
        items.push(
            createCommandItem('convert-to-pdf', t('menu.convertToPdf'), 'i-ph-arrows-clockwise', {disabled: !hasInteractiveDocument.value}),
        );
    }

    return items;
}

function buildEditItems() {
    const items: IToolbarOverflowMenuCommandItem[] = [];

    if (!hasEditItems.value) {
        return items;
    }

    const historyDisabled = !hasInteractiveDocument.value || isHistoryBusy || isAnySaving || isDjvuMode;
    if (shouldShowRelocatedCommand('undo')) {
        items.push(createReaderCommandItem('undo', 'undo', t('toolbar.undo'), {disabled: historyDisabled || !canUndo}));
    }
    if (shouldShowRelocatedCommand('redo')) {
        items.push(createReaderCommandItem('redo', 'redo', t('toolbar.redo'), {disabled: historyDisabled || !canRedo}));
    }

    return items;
}

function buildToolItems() {
    const items: IToolbarOverflowMenuCommandItem[] = [];

    if (!hasToolItems.value) {
        return items;
    }

    if (shouldShowMenuCommand('capture-region', 3)) {
        items.push(
            createReaderCommandItem('capture-region', 'capture-region', t('toolbar.captureRegion'), {
                checked: isCapturingRegion,
                disabled: !hasInteractiveDocument.value || isDjvuMode,
            }),
        );
    }

    if (shouldShowMenuCommand('crop', 3)) {
        items.push(
            createReaderCommandItem('crop', 'crop', t('toolbar.crop'), {
                checked: isCropSelecting,
                disabled: !hasInteractiveDocument.value || isDjvuMode,
            }),
        );
    }

    if (shouldShowMenuCommand('quick-note', 4)) {
        items.push(
            createReaderCommandItem('quick-note', 'quick-note', t('annotations.createNotes'), {
                checked: isPlacingPageNote,
                disabled: !hasInteractiveDocument.value || isDjvuMode,
            }),
        );
    }

    if (shouldShowMenuCommand('scan-cleanup', 1)) {
        items.push(
            createCommandItem('open-scan-cleanup', scanCleanupLabel || t('scanCleanup.button'), undefined, {
                checked: scanCleanupRunning,
                disabled: scanCleanupDisabled,
                slot: 'scan-cleanup',
            }),
        );
    }

    if (shouldShowMenuCommand('ocr', 1)) {
        items.push(createReaderCommandItem('ocr', 'open-ocr', t('ocr.button'), {disabled: ocrDisabled || isDjvuMode}));
    }

    if (shouldShowMenuCommand('export-docx', 1)) {
        items.push(
            createCommandItem(
                'export-docx',
                isExportingDocx ? t('ocr.cancel') : t('toolbar.exportDocx'),
                isExportingDocx ? 'i-ph-stop' : getReaderCommandMenuIcon('export-docx'),
                {disabled: !isExportingDocx && (!hasInteractiveDocument.value || !canExportDocx || isAnySaving || isHistoryBusy)},
            ),
        );
    }

    return items;
}

function buildViewItems() {
    const items: IToolbarOverflowMenuCommandItem[] = [];

    if (!hasViewItems.value) {
        return items;
    }

    if (shouldShowNavigationHistoryCommand('navigate-back')) {
        items.push(
            createReaderCommandItem('navigate-back', 'navigate-back', t('toolbar.navigateBack'), {
                disabled: !hasInteractiveDocument.value || !canNavigateBack,
            }),
        );
    }

    if (shouldShowNavigationHistoryCommand('navigate-forward')) {
        items.push(
            createReaderCommandItem('navigate-forward', 'navigate-forward', t('toolbar.navigateForward'), {
                disabled: !hasInteractiveDocument.value || !canNavigateForward,
            }),
        );
    }

    if (shouldShowMenuCommand('toggle-sidebar', 8)) {
        items.push(
            createReaderCommandItem('toggle-sidebar', 'toggle-sidebar', t('toolbar.toggleSidebar'), {
                checked: showSidebar,
                disabled: !hasInteractiveDocument.value || canToggleSidebar === false,
            }),
        );
    }

    // Commands a document cannot use stay in place, disabled, so switching to
    // another document never moves a focused entry onto a different command.
    if (shouldShowMenuCommand('view-mode', 2)) {
        items.push(
            createViewModeItem('single', t('zoom.singlePage'), 'i-ph-file'),
            createViewModeItem('facing', t('zoom.facingPages'), 'i-ph-book-open'),
            createViewModeItem('facing-first-single', t('zoom.facingWithFirstSingle'), undefined, 'facing-first-single'),
        );
    }

    if (shouldShowMenuCommand('fit-width', 2)) {
        items.push(
            createReaderCommandItem('fit-width', 'fit-width', t('zoom.fitWidth'), {
                checked: isFitWidthActive,
                disabled: !hasInteractiveDocument.value,
            }),
        );
    }

    if (shouldShowMenuCommand('fit-height', 2)) {
        items.push(
            createReaderCommandItem('fit-height', 'fit-height', t('zoom.fitHeight'), {
                checked: isFitHeightActive,
                disabled: !hasInteractiveDocument.value,
            }),
        );
    }

    if (shouldShowMenuCommand('continuous-scroll', 2)) {
        items.push(
            createReaderCommandItem('continuous-scroll', 'toggle-continuous-scroll', t('zoom.continuousScroll'), {
                checked: continuousScroll,
                disabled: !hasInteractiveDocument.value || !canToggleContinuousScroll,
            }),
        );
    }

    if (shouldShowMenuCommand('drag-mode', 4)) {
        items.push(
            createReaderCommandItem('drag-mode', 'enable-drag', t('zoom.handTool'), {
                checked: dragMode && !isPlacingPageNote,
                disabled: !hasInteractiveDocument.value,
            }),
        );
    }

    if (shouldShowMenuCommand('text-select', 4)) {
        items.push(
            createReaderCommandItem('text-select', 'disable-drag', t('zoom.textSelect'), {
                checked: !dragMode && !isPlacingPageNote,
                disabled: !hasInteractiveDocument.value,
            }),
        );
    }

    if (shouldShowMenuCommand('fullscreen', 8)) {
        items.push(
            createCommandItem(
                'toggle-fullscreen',
                t('toolbar.fullscreen'),
                isFullscreen.value ? 'i-ph-corners-in' : getReaderCommandMenuIcon('fullscreen'),
                {disabled: !hasInteractiveDocument.value || !fullscreenSupported.value},
            ),
        );
    }

    return items;
}

function buildShellItems() {
    if (!hasShellItems.value) {
        return [];
    }

    const items: IToolbarOverflowMenuCommandItem[] = [];
    if (canUseAssistant && collapseTier >= 8) {
        items.push(
            createCommandItem('toggle-assistant', assistantLabel || t('assistant.toggle'), 'i-ph-sparkle', {
                checked: assistantOpen,
                disabled: !assistantAvailable,
            }),
        );
    }
    if (shouldShowMenuCommand('settings', 8)) {
        items.push(createReaderCommandItem('settings', 'open-settings', t('toolbar.settings')));
    }
    return items;
}

function createMenuSection(label: string, sectionItems: IToolbarOverflowMenuCommandItem[]): TToolbarOverflowMenuItem[] {
    return sectionItems.length === 0
        ? []
        : [
              {
                  type: 'label',
                  label,
              },
              ...sectionItems,
          ];
}

function createCommandItem(
    command: TToolbarOverflowMenuCommand,
    label: string,
    icon?: string,
    options: {
        checked?: boolean;
        disabled?: boolean;
        slot?: string;
    } = {},
): IToolbarOverflowMenuCommandItem {
    const item: IToolbarOverflowMenuCommandItem = {
        label,
        onSelect: () => handleMenuCommand(command),
    };

    if (icon !== undefined) {
        item.icon = icon;
    }

    applyMenuItemOptions(item, options);
    return item;
}

function createReaderCommandItem(
    readerCommand: TReaderCommandId,
    command: TToolbarOverflowMenuCommand,
    label: string,
    options: {
        checked?: boolean;
        disabled?: boolean;
        slot?: string;
    } = {},
) {
    return createCommandItem(command, label, getReaderCommandMenuIcon(readerCommand), options);
}

function createViewModeItem(mode: TPdfViewMode, label: string, icon?: string, slot?: string) {
    const item: IToolbarOverflowMenuCommandItem = {
        label,
        checked: viewMode === mode,
        disabled: !hasInteractiveDocument.value || !canUseViewModes,
        onSelect: () => handleViewModeCommand(mode),
    };

    if (icon !== undefined) {
        item.icon = icon;
    }

    if (slot !== undefined) {
        item.slot = slot;
    }

    if (item.checked) {
        item.class = 'is-active';
    }

    return item;
}

function applyMenuItemOptions(
    item: IToolbarOverflowMenuCommandItem,
    options: {
        checked?: boolean;
        disabled?: boolean;
        slot?: string;
    },
) {
    if (options.checked !== undefined) {
        item.checked = options.checked;
    }

    if (options.disabled !== undefined) {
        item.disabled = options.disabled;
    }

    if (options.slot !== undefined) {
        item.slot = options.slot;
    }

    if (item.checked) {
        item.class = 'is-active';
    }
}

function isOverflowMenuItemChecked(item: unknown) {
    return typeof item === 'object' && item != null && 'checked' in item ? item.checked === true : false;
}

function shouldShowMenuCommand(command: TReaderCommandId, requiredCollapseTier = Number.POSITIVE_INFINITY) {
    if (!isReaderCommandInMenu(surface, command)) {
        return false;
    }

    if (!isReaderCommandInline(surface, command)) {
        return true;
    }

    return collapseTier >= requiredCollapseTier;
}

function shouldShowNavigationHistoryCommand(command: 'navigate-back' | 'navigate-forward') {
    if (!isReaderCommandInMenu(surface, command)) {
        return false;
    }

    if (!isReaderCommandInline(surface, command)) {
        return true;
    }

    return navigationHistoryCollapsed || collapseTier >= 1;
}

// The toolbar hides Undo and Redo at tier 5 and Save and Print at tier 6.
function shouldShowRelocatedCommand(command: TReaderCommandId) {
    return shouldShowMenuCommand(command, command === 'undo' || command === 'redo' ? 5 : 6);
}
</script>

<style lang="scss">
.overflow-menu {
    min-width: min(var(--app-toolbar-overflow-menu-min-width), var(--app-floating-panel-viewport-width));
}

// A rule, not a separator entry, divides a shown section from the one before
// it, so no entry's position depends on which sections are shown.
.overflow-menu-section:not(:empty) ~ .overflow-menu-section:not(:empty) {
    margin-top: var(--app-space-sm);
    padding-top: var(--app-space-sm);
    border-top: var(--app-hairline-height) solid var(--app-toolbar-separator);
}

.overflow-menu-scan-cleanup-icon {
    position: relative;
}

.overflow-menu-running-dot {
    position: absolute;
    inset-inline-end: calc(-1 * var(--app-space-xs));
    inset-block-end: calc(-1 * var(--app-space-xs));
    width: var(--app-space-3xl);
    height: var(--app-space-3xl);
    border: 1px solid var(--ui-bg);
    border-radius: var(--app-radius-full);
    background: var(--ui-primary);
    animation: overflow-menu-running-pulse 1.4s ease-in-out infinite;
}

@media (prefers-reduced-motion: reduce) {
    .overflow-menu-running-dot {
        animation: none;
    }
}

@keyframes overflow-menu-running-pulse {
    50% {
        opacity: 0.45;
        transform: scale(0.8);
    }
}

.overflow-menu-check {
    width: var(--app-icon-size-md);
    height: var(--app-icon-size-md);
    color: var(--ui-text);
    flex-shrink: 0;
}
</style>

<style lang="scss" scoped>
.toolbar-icon-button {
    width: var(--toolbar-control-height, var(--app-toolbar-control-size));
    height: var(--toolbar-control-height, var(--app-toolbar-control-size));
    border: 1px solid transparent;
    border-radius: var(--app-toolbar-button-radius);
    color: var(--app-toolbar-control-inactive-fg);

    @include transition-properties($ease-fast, background-color, border-color, color, box-shadow);
}

.toolbar-icon-button:hover,
.toolbar-icon-button[aria-expanded='true'] {
    background: var(--app-toolbar-control-hover-bg);
    border-color: var(--app-toolbar-control-hover-border);
    color: var(--app-toolbar-control-hover-fg);
}

.toolbar-icon-button[aria-expanded='true'] {
    background: var(--app-toolbar-control-active-bg);
    border-color: var(--app-toolbar-control-active-border);
}

.toolbar-icon-button[aria-expanded='true']:hover {
    background: var(--app-toolbar-control-active-hover-bg);
    border-color: var(--app-toolbar-control-active-hover-border);
}

.toolbar-icon-button:focus {
    outline: none;
}

.toolbar-icon-button:focus-visible {
    box-shadow: inset 0 0 0 1px var(--app-toolbar-focus-ring);
    position: relative;
    z-index: var(--app-z-local-raised);
}

@media (forced-colors: active) {
    .toolbar-icon-button:focus-visible {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.toolbar-popover-trigger {
    display: inline-flex;
}
</style>
