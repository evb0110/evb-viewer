<template>
    <!-- The button itself is the menu's trigger, so closing returns focus to it. -->
    <span class="toolbar-popover-trigger">
        <AppTooltip
            :text="t('toolbar.moreTools')"
            :delay-duration="1200"
        >
            <!-- Android's overflow affordance: vertical dots sized with the other top bar icons. -->
            <UButton
                v-if="isCompactViewport"
                icon="i-ph-dots-three-vertical-bold"
                variant="ghost"
                color="neutral"
                data-compact-overflow-trigger
                :ui="{ leadingIcon: 'compact-topbar-icon' }"
                class="toolbar-icon-button"
                :aria-label="t('toolbar.moreTools')"
                aria-haspopup="dialog"
                :aria-expanded="hasOverflowMenuCommands ? isOpen : false"
                :disabled="!hasOverflowMenuCommands"
                @click="openCompactMenu"
            />
            <UDropdownMenu
                v-else
                v-model:open="isOpen"
                :modal="!isCompactViewport"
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

                <template #compact-document-info>
                    <div class="compact-document-info">
                        <span class="font-semibold">{{ documentInfo?.documentTitle }}</span>
                        <span class="text-muted">{{ compactDocumentDetails }}</span>
                    </div>
                </template>

                <template #print-current-page-leading>
                    <PrintCurrentPageIcon class="overflow-menu-icon toolbar-menu-icon" />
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
                    </span>
                </template>

                <template #item-trailing="{ item }">
                    <UIcon
                        v-if="isOverflowMenuItemChecked(item)"
                        name="i-ph-check"
                        class="overflow-menu-check"
                    />
                </template>
            </UDropdownMenu>
        </AppTooltip>
        <CompactTaskMenu
            v-if="isCompactViewport"
            v-model:open="isOpen"
            :title="compactSection ? compactSectionLabels[compactSection] : t('toolbar.moreTools')"
            :items="overflowMenuItems"
            :search-groups="compactSection === null ? compactItems?.searchGroups : undefined"
            :document-title="compactSection ? undefined : documentInfo?.documentTitle"
            :document-details="compactDocumentDetails"
            :can-go-back="compactSection !== null"
            @back="compactSection = null"
        />
    </span>
</template>

<script setup lang="ts">
import CompactTaskMenu from '@app/components/toolbar/CompactTaskMenu.vue';
import { useBrowserMenuItems, type IBrowserMenuCommandItem } from '@app/composables/useBrowserMenuItems';
import { COMPACT_MENU_PARTITION } from '@app/utils/compactMenuPartition';
import type { IWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import type { TPdfViewMode } from '@contracts/shared';
import PrintCurrentPageIcon from '@app/components/icons/PrintCurrentPageIcon.vue';
import { ScanCleanupScissorsIcon } from '@app/modules/scan-cleanup/public/runtime';
import { isReaderPrintCommandDisabled } from '@app/utils/isReaderPrintCommandDisabled';
import {
    isReaderCommandInMenu,
    isReaderCommandInline,
    type TReaderCommandId,
    type IReaderCommandSurface,
} from '@app/utils/readerCommandSurface';
import { getReaderCommandMenuIcon } from '@app/utils/readerCommandIcons';
import { useRuntimeEnvironment } from '@app/composables/useRuntimeEnvironment';
import { useMenuFocusPreservation } from '@app/composables/useMenuFocusPreservation';
import { useBackDismissal } from '@app/composables/androidBackStack';
import { keepMovedFocus } from '@app/utils/menuFocus';

const { t } = useTypedI18n();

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
    | 'toggle-text-review'
    | 'toggle-sidebar'
    | 'fit-width'
    | 'fit-height'
    | 'enable-drag'
    | 'disable-drag'
    | 'toggle-equalize-page-widths'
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
          slot?: string;
      }
    | IToolbarOverflowMenuCommandItem;

interface IToolbarOverflowMenuCommandItem {
    type?: 'checkbox';
    label: string;
    icon?: string;
    slot?: string;
    disabled?: boolean;
    checked?: boolean;
    class?: string;
    submenuId?: string;
    radioGroup?: string;
    leading?: boolean;
    onSelect: (event?: Event) => void;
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
    showTextReview?: boolean;
    canReviewText?: boolean;
    dragMode: boolean;
    continuousScroll: boolean;
    equalizePageWidths: boolean;
    viewMode: TPdfViewMode;
    isDjvuMode: boolean;
    isFitWidthActive: boolean;
    isFitHeightActive: boolean;
    isCapturingRegion: boolean;
    isCropSelecting: boolean;
    isPlacingPageNote: boolean;
    documentBusy?: boolean;
    mutationLocked?: boolean;
    isFullscreen?: boolean;
    fullscreenSupported?: boolean;
    surface?: IReaderCommandSurface;
    triggerIcon: string;
    showDocumentSection?: boolean;
    documentInfo?: IWorkspaceToolbarSnapshot;
    compactAppCommands?: IBrowserMenuCommandItem[];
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
    isAnySaving?: boolean;
    isHistoryBusy?: boolean;
    isSaving?: boolean;
    isSavingAs?: boolean;
}

const {
    documentInfo,
    compactAppCommands = [],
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
    equalizePageWidths,
    documentBusy,
    mutationLocked,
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
    isPreparingPrint,
    isAnySaving = false,
    isHistoryBusy = false,
    isSaving = false,
    isSavingAs = false,
    open,
    showDocumentSection,
    showSidebar,
    showTextReview = false,
    canReviewText = false,
    surface = undefined,
    viewMode,
} = defineProps<IProps>();

const emit = defineEmits<{
    'open-annotate': [];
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
    'toggle-text-review': [];
    'toggle-sidebar': [];
    'fit-width': [];
    'fit-height': [];
    'enable-drag': [];
    'disable-drag': [];
    'set-view-mode': [mode: TPdfViewMode];
    'update:equalizePageWidths': [value: boolean];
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
    'toggle-text-review': () => emit('toggle-text-review'),
    'toggle-sidebar': () => emit('toggle-sidebar'),
    'fit-width': () => emit('fit-width'),
    'fit-height': () => emit('fit-height'),
    'enable-drag': () => emit('enable-drag'),
    'disable-drag': () => emit('disable-drag'),
    'toggle-equalize-page-widths': () => emit('update:equalizePageWidths', !equalizePageWidths),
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
const hasMutableDocument = computed(() => hasInteractiveDocument.value && mutationLocked !== true);
const isPrintCommandDisabled = computed(() =>
    isReaderPrintCommandDisabled({
        hasInteractiveDocument: hasMutableDocument.value,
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
const { isBrowserRuntime } = useRuntimeEnvironment();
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
        shouldShowMenuCommand('toggle-text-review', 1) ||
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

const { isCompactViewport } = useCompactViewport();
const compactDocumentMenu = computed(() => isCompactViewport.value && documentInfo !== undefined);
const { createMenuEventItem, menuState, sharePdfItems } = useBrowserMenuItems(close);
const compactDocumentDetails = computed(() => {
    if (!documentInfo) {
        return '';
    }
    return [
        documentInfo.totalPages > 0 ? t('mobile.pageProgress', { current: documentInfo.currentPage, total: documentInfo.totalPages }) : '',
        documentInfo.fileSizeLabel,
        Math.round(documentInfo.effectiveZoom * 100) + '%',
    ]
        .filter(Boolean)
        .join(' · ');
});

type TCompactSection = (typeof COMPACT_MENU_PARTITION.documentSections)[number];
const COMPACT_SECTION_ICONS = {
    file: 'i-ph-file',
    edit: 'i-ph-pencil-simple-line',
    pages: 'i-ph-files',
    view: 'i-ph-eye',
} as const satisfies Readonly<Record<TCompactSection, string>>;
const compactSection = shallowRef<TCompactSection | null>(null);
const compactSectionLabels = computed(() => ({
    file: t('menu.file'),
    edit: t('menu.edit'),
    pages: t('menu.pages'),
    view: t('menu.view'),
}));
watch(isOpen, (open) => {
    if (!open) {
        compactSection.value = null;
    }
});
useBackDismissal(
    () => isOpen.value && compactSection.value !== null,
    () => {
        compactSection.value = null;
    },
);

function openCompactMenu(event: MouseEvent) {
    if (event.currentTarget instanceof HTMLElement) {
        event.currentTarget.focus({ preventScroll: true });
    }
    isOpen.value = true;
}

function buildCompactDocumentMenu(info: IWorkspaceToolbarSnapshot) {
    const mutationDisabled = !hasMutableDocument.value || isAnySaving || isHistoryBusy;
    const pageCount = info.selectedPageCount ?? 0;
    const selected = menuState.value?.canMutatePages === true && pageCount > 0;
    const save = createMenuEventItem('onMenuSave', t(info.localPdfSaveKey ?? 'toolbar.save'), 'i-ph-floppy-disk', {
        disabled: mutationDisabled || !canSave,
    });
    if (info.saveDotState === 'dirty' || info.saveDotState === 'failed') {
        save.class = 'compact-save-primary';
    }
    const primary = [
        save,
        createMenuEventItem('onMenuSaveAs', t('toolbar.saveAs'), 'i-ph-download-simple', { disabled: mutationDisabled || !canSaveAs }),
        ...sharePdfItems(info.sharePdfState),
        ...(canConvertToPdf
            ? [createCommandItem('convert-to-pdf', t('menu.convertToPdf'), 'i-ph-arrows-clockwise', { disabled: mutationDisabled })]
            : []),
    ];
    const groups = {
        file: [
            ...(info.canRepairSave
                ? [createMenuEventItem('onMenuRepairSave', t('menu.repairAndSave'), 'i-ph-magic-wand', { disabled: mutationDisabled })]
                : []),
            ...(info.canOptimizePdf
                ? [
                      createMenuEventItem('onMenuOptimizePdfForInteraction', t('menu.optimizePdfForInteraction'), 'i-ph-gauge', {
                          disabled: mutationDisabled,
                      }),
                  ]
                : []),
            createMenuEventItem('onMenuPrint', t('toolbar.print'), 'i-ph-printer', { disabled: isPrintCommandDisabled.value }),
            createMenuEventItem('onMenuPrintCurrentPage', t('menu.printCurrentPage'), undefined, {
                disabled: isPrintCommandDisabled.value,
                slot: 'print-current-page',
            }),
            createMenuEventItem('onMenuExportImages', t('menu.exportImages'), 'i-ph-image', { disabled: documentBusy === true }),
            createMenuEventItem('onMenuExportMultiPageTiff', t('menu.exportMultiPageTiff'), 'i-ph-images', {
                disabled: documentBusy === true,
            }),
            createMenuEventItem('onMenuCloseTab', t('menu.closeTab'), 'i-ph-x', { disabled: menuState.value?.canCloseTab !== true }),
        ],
        edit: [
            createMenuEventItem('onMenuUndo', t('toolbar.undo'), 'i-ph-arrow-u-up-left', { disabled: mutationDisabled || !canUndo }),
            createMenuEventItem('onMenuRedo', t('toolbar.redo'), 'i-ph-arrow-u-up-right', { disabled: mutationDisabled || !canRedo }),
            createMenuEventItem('onMenuInsertImageFromFile', t('menu.insertImageFromFile'), 'i-ph-image', {
                disabled: mutationDisabled || !info.viewerCapabilities.pdfMutationActions,
            }),
            createMenuEventItem('onMenuPasteImageFromClipboard', t('menu.pasteImageFromClipboard'), 'i-ph-clipboard-text', {
                disabled: mutationDisabled || !info.viewerCapabilities.pdfMutationActions,
            }),
        ],
        tools: [
            ...(info.viewerCapabilities.pdfMutationActions
                ? [
                      buildMenuItem(
                          t('mobile.annotate'),
                          () => {
                              emit('open-annotate');
                              close();
                          },
                          'i-ph-pen-nib',
                          { disabled: mutationDisabled },
                      ),
                  ]
                : []),
            ...buildToolItems(),
        ],
        pages: info.viewerCapabilities.pdfMutationActions
            ? [
                  createMenuEventItem('onMenuDeletePages', t('menu.deleteSelectedPages'), 'i-ph-trash', {
                      disabled: !selected || pageCount >= info.totalPages,
                  }),
                  createMenuEventItem('onMenuExtractPages', t('menu.extractSelectedPages'), 'i-ph-export', { disabled: !selected }),
                  createMenuEventItem('onMenuRotateCw', t('menu.rotateClockwise'), 'i-ph-arrow-clockwise', { disabled: !selected }),
                  createMenuEventItem('onMenuRotateCcw', t('menu.rotateCounterclockwise'), 'i-ph-arrow-counter-clockwise', {
                      disabled: !selected,
                  }),
                  createMenuEventItem('onMenuInsertPages', t('menu.insertPages'), 'i-ph-file-plus', {
                      disabled: menuState.value?.canMutatePages !== true,
                  }),
              ]
            : [],
        view: [
            ...buildViewItems(),
            createMenuEventItem('onMenuZoomIn', t('menu.zoomIn'), 'i-ph-plus', { disabled: documentBusy === true }),
            createMenuEventItem('onMenuZoomOut', t('menu.zoomOut'), 'i-ph-minus', { disabled: documentBusy === true }),
            createMenuEventItem('onMenuActualSize', t('menu.actualSize'), 'i-ph-corners-in', { disabled: documentBusy === true }),
            createMenuEventItem('onMenuViewRotationCw', t('menu.rotateViewClockwise'), 'i-ph-arrow-clockwise', {
                disabled: !info.viewerCapabilities.viewRotation,
            }),
            createMenuEventItem('onMenuViewRotationCcw', t('menu.rotateViewCounterclockwise'), 'i-ph-arrow-counter-clockwise', {
                disabled: !info.viewerCapabilities.viewRotation,
            }),
        ],
    };
    // Keep direct actions in reach. Filtering uses the very same commands and
    // availability, including those one level down under File, Edit, Pages or View.
    const tools = createMenuSection(t('mobile.tools'), [
        ...buildSidebarItems(),
        ...groups.tools.filter((item) => item.leading),
        ...groups.tools.filter((item) => !item.leading),
    ]);
    const sections = COMPACT_MENU_PARTITION.documentSections.filter((kind) => groups[kind].length > 0);
    const root: TToolbarOverflowMenuItem[][] = [
        [{ type: 'label', label: t('mobile.documentInfo'), slot: 'compact-document-info' }, ...primary],
        tools,
        sections.map((kind) =>
            buildMenuItem(
                compactSectionLabels.value[kind],
                (event) => {
                    event?.preventDefault();
                    compactSection.value = kind;
                },
                COMPACT_SECTION_ICONS[kind],
                { submenu: kind },
            ),
        ),
    ];
    const searchGroups = [
        primary,
        tools,
        ...sections.map((kind) => createMenuSection(compactSectionLabels.value[kind], groups[kind])),
        createMenuSection(t('mobile.app'), compactAppCommands),
    ];
    return { root, groups, searchGroups };
}

const compactItems = computed(() => (isCompactViewport.value && documentInfo ? buildCompactDocumentMenu(documentInfo) : null));

// The dropdown keys its groups and entries by position, so each section is a
// group of its own: one section's entries coming or going with the toolbar's
// width or the document never moves another section's.
const overflowMenuItems = computed(() =>
    compactItems.value
        ? compactSection.value === null
            ? compactItems.value.root
            : [compactItems.value.groups[compactSection.value]]
        : [
              createMenuSection(t('menu.file'), buildDocumentItems()),
              createMenuSection(t('menu.edit'), buildEditItems()),
              createMenuSection(t('toolbar.annotations'), buildToolItems()),
              createMenuSection(t('menu.view'), buildViewItems()),
              createMenuSection(t('toolbar.moreTools'), buildShellItems()),
          ],
);
useMenuFocusPreservation(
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

    const saveBaseDisabled = !hasMutableDocument.value || isAnySaving || isHistoryBusy || isDjvuMode;

    if (shouldShowMenuCommand('open-file', 8)) {
        items.push(createReaderCommandItem('open-file', 'open-file', t('toolbar.openPdf')));
    }

    if (shouldShowRelocatedCommand('save')) {
        items.push(
            createReaderCommandItem('save', 'save', t(documentInfo?.localPdfSaveKey ?? 'toolbar.save'), {
                disabled: saveBaseDisabled || !canSave || isSaving,
            }),
        );
    }

    if (shouldShowRelocatedCommand('save-as')) {
        items.push(
            createReaderCommandItem('save-as', 'save-as', t('toolbar.saveAs'), { disabled: saveBaseDisabled || !canSaveAs || isSavingAs }),
        );
    }

    if (shouldShowRelocatedCommand('print')) {
        items.push(createReaderCommandItem('print', 'print', t('toolbar.print'), { disabled: isPrintCommandDisabled.value }));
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
            createCommandItem('convert-to-pdf', t('menu.convertToPdf'), 'i-ph-arrows-clockwise', { disabled: !hasMutableDocument.value }),
        );
    }

    return items;
}

function buildEditItems() {
    const items: IToolbarOverflowMenuCommandItem[] = [];

    if (!hasEditItems.value) {
        return items;
    }

    const historyDisabled = !hasMutableDocument.value || isHistoryBusy || isAnySaving || isDjvuMode;
    if (shouldShowRelocatedCommand('undo')) {
        items.push(createReaderCommandItem('undo', 'undo', t('toolbar.undo'), { disabled: historyDisabled || !canUndo }));
    }
    if (shouldShowRelocatedCommand('redo')) {
        items.push(createReaderCommandItem('redo', 'redo', t('toolbar.redo'), { disabled: historyDisabled || !canRedo }));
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
                disabled: !hasMutableDocument.value || isDjvuMode,
            }),
        );
    }

    if (shouldShowMenuCommand('quick-note', 4)) {
        items.push(
            createReaderCommandItem('quick-note', 'quick-note', t('annotations.createNotes'), {
                checked: isPlacingPageNote,
                disabled: !hasMutableDocument.value || isDjvuMode,
            }),
        );
    }

    if (shouldShowMenuCommand('scan-cleanup', 1)) {
        items.push(
            createCommandItem('open-scan-cleanup', scanCleanupLabel || t('scanCleanup.button'), undefined, {
                checked: scanCleanupRunning,
                disabled: scanCleanupDisabled,
                slot: 'scan-cleanup',
                leading: true,
            }),
        );
    }

    if (shouldShowMenuCommand('ocr', 1)) {
        items.push(createReaderCommandItem('ocr', 'open-ocr', t('ocr.button'), { disabled: ocrDisabled || isDjvuMode, leading: true }));
    }

    if (shouldShowMenuCommand('toggle-text-review', 1)) {
        items.push(
            createReaderCommandItem('toggle-text-review', 'toggle-text-review', t('textReview.title'), {
                disabled: !hasInteractiveDocument.value || !canReviewText,
                toggle: true,
                checked: showTextReview,
            }),
        );
    }

    if (shouldShowMenuCommand('export-docx', 1)) {
        items.push(
            createCommandItem(
                'export-docx',
                isExportingDocx ? t('toolbar.cancelDocxExport') : t('toolbar.exportDocx'),
                isExportingDocx ? 'i-ph-stop' : getReaderCommandMenuIcon('export-docx'),
                { disabled: !isExportingDocx && (!hasMutableDocument.value || !canExportDocx || isAnySaving || isHistoryBusy) },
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

    if (!compactDocumentMenu.value) {
        items.push(...buildSidebarItems());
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
                radioGroup: 'fit',
                checked: isFitWidthActive,
                disabled: !hasInteractiveDocument.value,
            }),
        );
    }

    if (shouldShowMenuCommand('fit-height', 2)) {
        items.push(
            createReaderCommandItem('fit-height', 'fit-height', t('zoom.fitHeight'), {
                radioGroup: 'fit',
                checked: isFitHeightActive,
                disabled: !hasInteractiveDocument.value,
            }),
        );
    }

    if (compactDocumentMenu.value) {
        items.push(
            createCommandItem('toggle-equalize-page-widths', t('zoom.equalizePageWidths'), 'i-ph-arrows-out-line-horizontal', {
                toggle: true,
                checked: equalizePageWidths,
                disabled: !hasInteractiveDocument.value || !documentInfo?.viewerCapabilities.equalizePageWidths,
            }),
        );
    }

    if (shouldShowMenuCommand('continuous-scroll', 2)) {
        items.push(
            createReaderCommandItem('continuous-scroll', 'toggle-continuous-scroll', t('zoom.continuousScroll'), {
                toggle: true,
                checked: continuousScroll,
                disabled: !hasInteractiveDocument.value || !canToggleContinuousScroll,
            }),
        );
    }

    if (shouldShowMenuCommand('drag-mode', 4)) {
        items.push(
            createReaderCommandItem('drag-mode', 'enable-drag', t('zoom.handTool'), {
                radioGroup: 'pointer',
                checked: dragMode && !isPlacingPageNote,
                disabled: !hasInteractiveDocument.value,
            }),
        );
    }

    if (shouldShowMenuCommand('text-select', 4)) {
        items.push(
            createReaderCommandItem('text-select', 'disable-drag', t('zoom.textSelect'), {
                radioGroup: 'pointer',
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
                { disabled: !hasInteractiveDocument.value || !fullscreenSupported.value },
            ),
        );
    }

    return items;
}

function buildSidebarItems() {
    if (!shouldShowMenuCommand('toggle-sidebar', 8)) {
        return [];
    }
    return [
        createReaderCommandItem(
            'toggle-sidebar',
            'toggle-sidebar',
            isCompactViewport.value ? t('mobile.pagesAndBookmarks') : t('toolbar.toggleSidebar'),
            {
                toggle: true,
                checked: showSidebar,
                disabled: !hasInteractiveDocument.value || canToggleSidebar === false,
            },
        ),
    ];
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

interface IOverflowMenuItemOptions {
    toggle?: boolean;
    checked?: boolean;
    disabled?: boolean;
    slot?: string | undefined;
    submenu?: TCompactSection;
    radioGroup?: 'layout' | 'fit' | 'pointer';
    /** Listed first among a phone's tools. */
    leading?: boolean;
}

function buildMenuItem(
    label: string,
    onSelect: (event?: Event) => void,
    icon?: string,
    options: IOverflowMenuItemOptions = {},
): IToolbarOverflowMenuCommandItem {
    return {
        label,
        onSelect,
        ...(icon !== undefined ? { icon } : {}),
        ...(options.checked !== undefined ? { checked: options.checked } : {}),
        ...(options.toggle && isCompactViewport.value ? { type: 'checkbox' as const } : {}),
        ...(options.submenu ? { submenuId: options.submenu } : {}),
        ...(options.radioGroup && isCompactViewport.value ? { radioGroup: options.radioGroup } : {}),
        ...(options.leading ? { leading: true } : {}),
        ...(options.disabled !== undefined ? { disabled: options.disabled } : {}),
        ...(options.slot !== undefined ? { slot: options.slot } : {}),
        ...(options.checked ? { class: 'is-active' } : {}),
    };
}

function createCommandItem(
    command: TToolbarOverflowMenuCommand,
    label: string,
    icon?: string,
    options?: IOverflowMenuItemOptions,
): IToolbarOverflowMenuCommandItem {
    return buildMenuItem(label, () => handleMenuCommand(command), icon, options);
}

function createReaderCommandItem(
    readerCommand: TReaderCommandId,
    command: TToolbarOverflowMenuCommand,
    label: string,
    options?: IOverflowMenuItemOptions,
) {
    return createCommandItem(command, label, getReaderCommandMenuIcon(readerCommand), options);
}

function createViewModeItem(mode: TPdfViewMode, label: string, icon?: string, slot?: string) {
    return buildMenuItem(label, () => handleViewModeCommand(mode), icon, {
        radioGroup: 'layout',
        checked: viewMode === mode,
        disabled: !hasInteractiveDocument.value || !canUseViewModes,
        slot,
    });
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

<style scoped>
:global(.overflow-menu) {
    min-width: min(var(--app-toolbar-overflow-menu-min-width), var(--app-floating-panel-viewport-width));
}

/* A rule, not a separator entry, divides a shown section from the one before
   it, so no entry's position depends on which sections are shown. */
:global(.overflow-menu-section:not(:empty) ~ .overflow-menu-section:not(:empty)) {
    margin-top: var(--app-space-sm);
    padding-top: var(--app-space-sm);
    border-top: var(--app-hairline-height) solid var(--app-toolbar-separator);
}

:global(.overflow-menu-scan-cleanup-icon) {
    position: relative;
}

:global(.overflow-menu-check) {
    width: var(--app-icon-size-md);
    height: var(--app-icon-size-md);
    color: var(--ui-text);
    flex-shrink: 0;
}

.toolbar-icon-button {
    width: var(--toolbar-control-height, var(--app-toolbar-control-size));
    height: var(--toolbar-control-height, var(--app-toolbar-control-size));
    border: 1px solid transparent;
    border-radius: var(--app-toolbar-button-radius);
    color: var(--app-toolbar-control-inactive-fg);
    transition:
        background-color var(--app-transition-fast),
        border-color var(--app-transition-fast),
        color var(--app-transition-fast),
        box-shadow var(--app-transition-fast);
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

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    :global(html[data-shell-runtime='browser'] .overflow-menu.toolbar-menu-panel) {
        inline-size: min(20rem, var(--app-floating-panel-viewport-width));
        max-block-size: var(--reka-dropdown-menu-content-available-height);
        overflow: hidden;
    }

    /* Keep the menu surface separate from its scrolling viewport on Android. */
    :global(html[data-shell-runtime='browser'] .overflow-menu.toolbar-menu-panel > [data-slot='viewport']) {
        min-block-size: 0;
        overscroll-behavior: contain;
        background: var(--app-toolbar-menu-popover-bg);
    }

    :global(html[data-shell-runtime='browser'] .overflow-menu .overflow-menu-label) {
        overflow: visible;
        hyphens: auto;
        overflow-wrap: anywhere;
        white-space: normal;
        text-overflow: clip;
        line-height: var(--app-line-height-text);
    }

    :global(html[data-shell-runtime='browser'] .compact-save-primary) {
        color: var(--ui-primary);
        font-weight: var(--app-font-weight-semibold);
    }

    html[data-shell-runtime='browser'] .toolbar-popover-trigger :deep(.toolbar-icon-button) {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
    }
}

.compact-document-info {
    display: flex;
    flex-direction: column;
    min-inline-size: 0;
    overflow-wrap: anywhere;
    padding: var(--app-space-md);
    text-transform: none;
    white-space: normal;
}
</style>
