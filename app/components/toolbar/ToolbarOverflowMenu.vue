<template>
    <!-- Both the wide row and More tools use the same command definitions,
         availability and handlers, scoped to the active reader. -->
    <Teleport
        defer
        v-if="!isCompactViewport"
        to="#editor-global-reader-tasks"
    >
        <AppDropdownMenu
            v-for="group in taskMenus"
            :key="group.id"
            :open="open && activeMenu === group.id"
            :items="group.items"
            :modal="false"
            :content="contentOptions"
            content-class="toolbar-task-menu toolbar-menu-panel toolbar-menu-panel--sectioned"
            @update:open="updateMenu(group.id, $event)"
        >
            <button
                type="button"
                class="toolbar-task-trigger"
                :class="{ 'is-active': group.active }"
                :aria-label="group.label"
                :aria-expanded="open && activeMenu === group.id"
                aria-haspopup="menu"
            >
                <AppIcon
                    v-if="group.id === 'annotate'"
                    name="i-ph-pen-nib"
                    class="toolbar-task-icon"
                />
                <span>{{ group.label }}</span>
                <AppIcon
                    name="i-ph-caret-down"
                    class="toolbar-task-chevron"
                />
            </button>
            <template #scan-cleanup-leading>
                <ScanCleanupScissorsIcon class="toolbar-menu-icon toolbar-menu-scan-cleanup-icon" />
            </template>
        </AppDropdownMenu>
    </Teleport>
    <span class="toolbar-popover-trigger">
        <AppTooltip
            :text="t('toolbar.moreTools')"
            :delay-duration="1200"
        >
            <AppButton
                :icon="isCompactViewport ? 'i-ph-dots-three-vertical-bold' : 'i-ph-dots-three'"
                variant="ghost"
                color="neutral"
                :data-compact-overflow-trigger="isCompactViewport ? '' : undefined"
                :icon-class="isCompactViewport ? 'compact-topbar-icon' : undefined"
                class="toolbar-icon-button"
                :aria-label="t('toolbar.moreTools')"
                aria-haspopup="dialog"
                :aria-expanded="directoryOpen"
                @click="openDirectory"
            />
        </AppTooltip>
        <CompactTaskMenu
            v-model:open="directoryOpen"
            :fullscreen="isCompactViewport"
            :title="section ? sectionLabels[section] : t('toolbar.moreTools')"
            :items="section ? [groups[section]] : root"
            :search-groups="section ? undefined : searchGroups"
            :document-title="section ? undefined : info.documentTitle"
            :document-details="documentDetails"
            :can-go-back="section !== null"
            @back="section = null"
        />
    </span>
</template>

<script setup lang="ts">
import CompactTaskMenu from '@app/components/toolbar/CompactTaskMenu.vue';
import { useBrowserMenuItems, type IBrowserMenuCommandItem } from '@app/composables/useBrowserMenuItems';
import { COMPACT_MENU_PARTITION } from '@app/utils/compactMenuPartition';
import type { IWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import type { TPdfViewMode } from '@contracts/shared';
import type { TAnnotationTool } from '@app/types/annotations';
import { isAuthoringAnnotationTool } from '@app/modules/pdf-viewer/public/annotations';
import { ANNOTATION_MENU_TOOLS } from '@app/utils/annotationMenuTools';
import { ScanCleanupScissorsIcon } from '@app/modules/scan-cleanup/public/runtime';
import { isReaderPrintCommandDisabled } from '@app/utils/isReaderPrintCommandDisabled';
import { isReaderCommandInMenu, type IReaderCommandSurface } from '@app/utils/readerCommandSurface';
import { getReaderCommandMenuIcon } from '@app/utils/readerCommandIcons';
import { useRuntimeEnvironment } from '@app/composables/useRuntimeEnvironment';
import { useMenuFocusPreservation } from '@app/composables/useMenuFocusPreservation';
import { useBackDismissal } from '@app/composables/androidBackStack';
import { keepMovedFocus } from '@app/utils/menuFocus';

const {
    open,
    documentInfo: info,
    compactAppCommands,
    scanCleanupRunning,
    scanCleanupLabel,
    canUseAssistant,
    assistantAvailable,
    assistantOpen,
    assistantLabel,
    equalizePageWidths,
    documentBusy,
    fullscreenSupported,
    hasPdf,
    isFullscreen,
    surface,
} = defineProps<{
    open: boolean;
    documentInfo: IWorkspaceToolbarSnapshot;
    compactAppCommands: IBrowserMenuCommandItem[];
    scanCleanupRunning: boolean;
    scanCleanupLabel: string;
    canUseAssistant: boolean;
    assistantAvailable: boolean;
    assistantOpen: boolean;
    assistantLabel: string;
    equalizePageWidths: boolean;
    documentBusy: boolean;
    fullscreenSupported: boolean;
    hasPdf: boolean;
    isFullscreen: boolean;
    surface: IReaderCommandSurface;
}>();

const emit = defineEmits<{
    'update:open': [value: boolean];
    'open-file': [];
    'open-search': [];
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
    'export-images': [];
    'export-tiff': [];
    'repair-save': [];
    'optimize-pdf': [];
    'toggle-assistant': [];
    'toggle-text-review': [];
    'toggle-sidebar': [];
    'fit-width': [];
    'fit-height': [];
    'zoom-in': [];
    'zoom-out': [];
    'actual-size': [];
    'rotate-view-cw': [];
    'rotate-view-ccw': [];
    'enable-drag': [];
    'disable-drag': [];
    'set-view-mode': [mode: TPdfViewMode];
    'update:equalizePageWidths': [value: boolean];
    'toggle-continuous-scroll': [];
    'capture-region': [];
    crop: [];
    'number-pages': [];
    'insert-pages': [];
    'delete-pages': [];
    'extract-pages': [];
    'rotate-cw': [];
    'rotate-ccw': [];
    'open-annotate': [];
    'open-annotations': [];
    'insert-image': [];
    'paste-image': [];
    'set-annotation-tool': [tool: TAnnotationTool];
    'quick-note': [];
    'toggle-fullscreen': [];
    'open-settings': [];
    'combine-files': [];
    'print-current-page': [];
    'convert-to-pdf': [];
}>();

interface ICommand extends IBrowserMenuCommandItem {
    radioGroup?: 'fit' | 'pointer' | 'layout';
}

type TMenu = 'annotate' | 'scan' | 'directory';
type TSection = (typeof COMPACT_MENU_PARTITION.documentSections)[number];
const { t } = useTypedI18n();
const { isBrowserRuntime } = useRuntimeEnvironment();
const { isCompactViewport } = useCompactViewport();
const { menuState, createMenuEventItem, sharePdfItems } = useBrowserMenuItems(close);

const activeMenu = ref<TMenu>('directory');
const section = shallowRef<TSection | null>(null);
const directoryOpen = computed({
    get: () => open && activeMenu.value === 'directory',
    set: (value: boolean) => updateMenu('directory', value),
});

function updateMenu(menu: TMenu, value: boolean) {
    if (value) {
        activeMenu.value = menu;
        emit('update:open', true);
    } else if (activeMenu.value === menu) {
        close();
    }
}

function openDirectory(event: MouseEvent) {
    if (event.currentTarget instanceof HTMLElement) {
        event.currentTarget.focus({ preventScroll: true });
    }
    directoryOpen.value = true;
}

function close() {
    emit('update:open', false);
}

watch(directoryOpen, (value) => {
    if (!value) {
        section.value = null;
    }
});
watch(isCompactViewport, () => {
    if (!directoryOpen.value) {
        close();
    }
});
useBackDismissal(
    () => directoryOpen.value && section.value !== null,
    () => {
        section.value = null;
    },
);
const contentOptions = {
    side: 'bottom',
    align: 'end',
    sideOffset: 5,
    collisionPadding: 8,
    hideWhenDetached: true,
    onCloseAutoFocus: keepMovedFocus,
} as const;
const interactive = computed(() => hasPdf && !documentBusy);
const locked = computed(() => !interactive.value || info.isMutationLocked || info.isAnySaving || info.isHistoryBusy);
const mutablePdf = computed(() => !locked.value && info.viewerCapabilities.pdfMutationActions);
const documentDetails = computed(() =>
    [
        info.totalPages > 0 ? t('mobile.pageProgress', { current: info.currentPage, total: info.totalPages }) : '',
        info.fileSizeLabel,
        Math.round(info.effectiveZoom * 100) + '%',
    ]
        .filter(Boolean)
        .join(' · '),
);

function command(label: string, icon: string, action: () => void, options: Omit<ICommand, 'label' | 'icon' | 'onSelect'> = {}): ICommand {
    return {
        label,
        icon,
        ...options,
        onSelect: () => {
            close();
            action();
        },
    };
}

const scanItems = computed(() => {
    const items: ICommand[] = [];
    if (isReaderCommandInMenu(surface, 'scan-cleanup')) {
        items.push(
            command(
                scanCleanupRunning ? scanCleanupLabel : t('toolbar.cleanUpScan'),
                getReaderCommandMenuIcon('scan-cleanup'),
                () => emit('open-scan-cleanup'),
                {
                    slot: 'scan-cleanup',
                    searchText: t('scanCleanup.button'),
                    checked: scanCleanupRunning,
                    disabled: info.scanCleanupDisabled,
                },
            ),
        );
    }
    if (isReaderCommandInMenu(surface, 'ocr')) {
        // A hidden run can always be opened for progress or cancellation.
        items.push(
            command(t('toolbar.recognizeText'), getReaderCommandMenuIcon('ocr'), () => emit('open-ocr'), {
                searchText: t('toolbar.recognitionSearchTerms'),
                disabled: info.ocrTriggerDisabled,
            }),
        );
    }
    if (isReaderCommandInMenu(surface, 'toggle-text-review')) {
        items.push(
            command(t('toolbar.reviewText'), getReaderCommandMenuIcon('toggle-text-review'), () => emit('toggle-text-review'), {
                type: 'checkbox',
                checked: info.showTextReview === true,
                searchText: t('textReview.title'),
                disabled: !interactive.value || !info.viewerCapabilities.pdfDocument || info.isDjvuMode,
            }),
        );
    }
    return items;
});

const imageItems = computed(() => [
    command(t('menu.insertImageFromFile'), 'i-ph-image', () => emit('insert-image'), { disabled: !mutablePdf.value }),
    command(t('menu.pasteImageFromClipboard'), 'i-ph-clipboard-text', () => emit('paste-image'), { disabled: !mutablePdf.value }),
]);
const annotationItems = computed(() => [
    ...ANNOTATION_MENU_TOOLS.map(({ tool, icon, label }) =>
        command(t(label), icon, () => (tool === 'note' ? emit('quick-note') : emit('set-annotation-tool', tool)), {
            checked: info.annotationTool === tool,
            type: 'checkbox',
            disabled: !mutablePdf.value,
        }),
    ),
    ...(isCompactViewport.value ? [] : imageItems.value),
    command(t('toolbar.annotations'), 'i-ph-chat-circle-dots', () => emit('open-annotations'), {
        type: 'checkbox',
        checked: info.sidebarTab === 'annotations' && info.showSidebar,
        disabled: !interactive.value || !info.viewerCapabilities.pdfMutationActions,
    }),
]);
const taskMenus = computed(() => [
    {
        id: 'annotate' as const,
        label: t('mobile.annotate'),
        items: annotationItems.value,
        active: isAuthoringAnnotationTool(info.annotationTool),
    },
    {
        id: 'scan' as const,
        label: t('toolbar.scanAndOcr'),
        items: scanItems.value,
        active: Boolean(info.showTextReview || scanCleanupRunning),
    },
]);

useMenuFocusPreservation(
    () => open && !directoryOpen.value,
    () => taskMenus.value,
    '.toolbar-task-menu',
);

const sectionLabels = computed(() => ({
    file: t('menu.file'),
    edit: t('menu.edit'),
    pages: t('menu.pages'),
    view: t('menu.view'),
    annotate: t('mobile.annotate'),
}));
const SECTION_ICONS = {
    file: 'i-ph-file',
    edit: 'i-ph-pencil-simple-line',
    pages: 'i-ph-files',
    view: 'i-ph-eye',
    annotate: 'i-ph-pen-nib',
} as const satisfies Readonly<Record<TSection, string>>;

const saveItems = computed(() => {
    const items: ICommand[] = [
        command(t(info.localPdfSaveKey ?? 'toolbar.save'), getReaderCommandMenuIcon('save'), () => emit('save'), {
            disabled: locked.value || !info.canSave,
            class: info.saveDotState === 'dirty' || info.saveDotState === 'failed' ? 'compact-save-primary' : '',
        }),
        command(t('toolbar.saveAs'), getReaderCommandMenuIcon('save-as'), () => emit('save-as'), {
            disabled: locked.value || !info.viewerCapabilities.saveAs,
        }),
        ...sharePdfItems(info.sharePdfState),
    ];
    if (info.viewerCapabilities.conversionDialog) {
        items.push(command(t('menu.convertToPdf'), 'i-ph-arrows-clockwise', () => emit('convert-to-pdf'), { disabled: locked.value }));
    }
    return items;
});

function fileItems(): ICommand[] {
    const printDisabled = isReaderPrintCommandDisabled({
        hasInteractiveDocument: interactive.value && !info.isMutationLocked,
        canPrint: info.viewerCapabilities.print,
        isPreparingPrint: info.isPreparingPrint,
        isAnySaving: info.isAnySaving,
        isHistoryBusy: info.isHistoryBusy,
    });
    const items: ICommand[] = [
        command(t('toolbar.print'), getReaderCommandMenuIcon('print'), () => emit('print'), { disabled: printDisabled }),
        command(t('menu.printCurrentPage'), getReaderCommandMenuIcon('print-current-page'), () => emit('print-current-page'), {
            disabled: printDisabled,
            slot: 'print-current-page',
        }),
        command(
            info.isExportingDocx ? t('toolbar.cancelDocxExport') : t('menu.exportDocx'),
            info.isExportingDocx ? 'i-ph-stop' : getReaderCommandMenuIcon('export-docx'),
            () => emit('export-docx'),
            { disabled: !info.isExportingDocx && (locked.value || !info.canExportDocx), searchText: 'Word DOCX' },
        ),
        command(t('menu.exportImages'), 'i-ph-image', () => emit('export-images'), { disabled: locked.value }),
        command(t('menu.exportMultiPageTiff'), 'i-ph-images', () => emit('export-tiff'), { disabled: locked.value }),
    ];
    if (info.viewerCapabilities.repairSave) {
        items.push(
            command(t('menu.repairAndSave'), 'i-ph-magic-wand', () => emit('repair-save'), {
                disabled: locked.value || !info.canRepairSave,
            }),
        );
    }
    if (info.viewerCapabilities.optimizePdf) {
        items.push(
            command(t('menu.optimizePdfForInteraction'), 'i-ph-gauge', () => emit('optimize-pdf'), {
                disabled: locked.value || !info.canOptimizePdf,
            }),
        );
    }
    if (isBrowserRuntime.value) {
        items.push(
            createMenuEventItem('onMenuCloseTab', t('menu.closeTab'), 'i-ph-x', { disabled: menuState.value?.canCloseTab !== true }),
        );
    }
    return items;
}

function pageItems(): ICommand[] {
    if (!info.viewerCapabilities.pdfMutationActions) {
        return [];
    }
    const count = info.selectedPageCount ?? 0;
    const disabled = locked.value || info.isPageOperationInProgress === true;
    const requiresSelection = disabled || count === 0;
    return [
        command(t('menu.insertPages'), 'i-ph-file-plus', () => emit('insert-pages'), { disabled }),
        command(t('menu.rotateClockwise'), 'i-ph-arrow-clockwise', () => emit('rotate-cw'), { disabled: requiresSelection }),
        command(t('menu.rotateCounterclockwise'), 'i-ph-arrow-counter-clockwise', () => emit('rotate-ccw'), {
            disabled: requiresSelection,
        }),
        command(t('toolbar.crop'), getReaderCommandMenuIcon('crop'), () => emit('crop'), {
            disabled: disabled || !info.viewerCapabilities.crop,
            checked: info.isCropSelecting,
        }),
        command(t('pageNumbering.numberPages'), 'i-ph-hash', () => emit('number-pages'), { disabled }),
        command(t('menu.extractSelectedPages'), 'i-ph-export', () => emit('extract-pages'), { disabled: requiresSelection }),
        command(t('menu.deleteSelectedPages'), 'i-ph-trash', () => emit('delete-pages'), {
            disabled: requiresSelection || count >= info.totalPages,
        }),
    ];
}

function viewItems(): ICommand[] {
    const disabled = !interactive.value;
    const layout = (mode: TPdfViewMode, label: string, icon: string) =>
        command(label, icon, () => emit('set-view-mode', mode), {
            radioGroup: 'layout',
            checked: info.viewMode === mode,
            disabled: disabled || !info.viewerCapabilities.viewMode,
            ...(mode === 'facing-first-single' ? { slot: 'facing-first-single' } : {}),
        });
    return [
        command(t('menu.zoomIn'), 'i-ph-plus', () => emit('zoom-in'), { disabled }),
        command(t('menu.zoomOut'), 'i-ph-minus', () => emit('zoom-out'), { disabled }),
        command(t('menu.actualSize'), 'i-ph-corners-in', () => emit('actual-size'), { disabled }),
        command(t('zoom.fitWidth'), getReaderCommandMenuIcon('fit-width'), () => emit('fit-width'), {
            radioGroup: 'fit',
            checked: info.isFitWidthActive,
            disabled,
        }),
        command(t('zoom.fitHeight'), getReaderCommandMenuIcon('fit-height'), () => emit('fit-height'), {
            radioGroup: 'fit',
            checked: info.isFitHeightActive,
            disabled,
        }),
        layout('single', t('zoom.singlePage'), 'i-ph-file'),
        layout('facing', t('zoom.facingPages'), 'i-ph-book-open'),
        layout('facing-first-single', t('zoom.facingWithFirstSingle'), 'i-ph-book-open'),
        command(
            t('zoom.equalizePageWidths'),
            'i-ph-arrows-out-line-horizontal',
            () => emit('update:equalizePageWidths', !equalizePageWidths),
            {
                type: 'checkbox',
                checked: equalizePageWidths,
                disabled: disabled || !info.viewerCapabilities.equalizePageWidths,
            },
        ),
        command(t('zoom.continuousScroll'), getReaderCommandMenuIcon('continuous-scroll'), () => emit('toggle-continuous-scroll'), {
            type: 'checkbox',
            checked: info.continuousScroll,
            disabled: disabled || !info.viewerCapabilities.continuousScroll,
        }),
        command(t('menu.rotateViewClockwise'), 'i-ph-arrow-clockwise', () => emit('rotate-view-cw'), {
            disabled: disabled || !info.viewerCapabilities.viewRotation,
        }),
        command(t('menu.rotateViewCounterclockwise'), 'i-ph-arrow-counter-clockwise', () => emit('rotate-view-ccw'), {
            disabled: disabled || !info.viewerCapabilities.viewRotation,
        }),
        command(t('toolbar.navigateBack'), getReaderCommandMenuIcon('navigate-back'), () => emit('navigate-back'), {
            disabled: disabled || !info.canNavigateBack,
        }),
        command(t('toolbar.navigateForward'), getReaderCommandMenuIcon('navigate-forward'), () => emit('navigate-forward'), {
            disabled: disabled || !info.canNavigateForward,
        }),
        command(t('zoom.handTool'), getReaderCommandMenuIcon('drag-mode'), () => emit('enable-drag'), {
            radioGroup: 'pointer',
            checked: info.dragMode && !isAuthoringAnnotationTool(info.annotationTool),
            disabled,
        }),
        command(t('zoom.textSelect'), getReaderCommandMenuIcon('text-select'), () => emit('disable-drag'), {
            radioGroup: 'pointer',
            checked: !info.dragMode && !isAuthoringAnnotationTool(info.annotationTool),
            disabled,
        }),
        command(t('toolbar.captureRegion'), getReaderCommandMenuIcon('capture-region'), () => emit('capture-region'), {
            checked: info.isCapturingRegion,
            disabled: disabled || !info.viewerCapabilities.regionCapture,
        }),
        command(
            t('toolbar.fullscreen'),
            isFullscreen ? 'i-ph-corners-in' : getReaderCommandMenuIcon('fullscreen'),
            () => emit('toggle-fullscreen'),
            { disabled: disabled || !fullscreenSupported },
        ),
    ];
}

const groups = computed(() => ({
    file: fileItems(),
    edit: [
        command(t('toolbar.undo'), getReaderCommandMenuIcon('undo'), () => emit('undo'), { disabled: locked.value || !info.canUndo }),
        command(t('toolbar.redo'), getReaderCommandMenuIcon('redo'), () => emit('redo'), { disabled: locked.value || !info.canRedo }),
        // The directory must release its focus trap before the reader focuses Find.
        command(t('menu.find'), 'i-ph-magnifying-glass', () => void nextTick(() => emit('open-search')), { disabled: !interactive.value }),
        ...(isCompactViewport.value ? imageItems.value : []),
    ],
    pages: pageItems(),
    view: viewItems(),
    annotate: annotationItems.value,
}));

const workspaceItems = computed(() => [
    command(t('menu.openFile'), getReaderCommandMenuIcon('open-file'), () => emit('open-file')),
    command(t('menu.combineFiles'), 'i-ph-stack-plus', () => emit('combine-files')),
    ...compactAppCommands,
    ...(canUseAssistant
        ? [
              command(assistantLabel, 'i-ph-sparkle', () => emit('toggle-assistant'), {
                  checked: assistantOpen,
                  disabled: !assistantAvailable,
              }),
          ]
        : []),
]);

const sidebarItem = computed(() =>
    command(
        isCompactViewport.value ? t('mobile.pagesAndBookmarks') : t('toolbar.toggleSidebar'),
        getReaderCommandMenuIcon('toggle-sidebar'),
        () => emit('toggle-sidebar'),
        {
            checked: info.showSidebar,
            disabled: !interactive.value || !info.canToggleSidebar,
            ...(isCompactViewport.value ? { type: 'checkbox' as const } : {}),
        },
    ),
);

function labeled(label: string, items: ICommand[]) {
    return items.length ? [{ type: 'label' as const, label }, ...items] : [];
}

const sections = computed(() => COMPACT_MENU_PARTITION.documentSections.filter((kind) => groups.value[kind].length));
const root = computed(() => {
    if (!hasPdf) {
        return [workspaceItems.value];
    }
    const links = sections.value.map((kind): ICommand => ({
        label: sectionLabels.value[kind],
        icon: SECTION_ICONS[kind],
        submenuId: kind,
        onSelect: (event) => {
            event?.preventDefault();
            section.value = kind;
        },
    }));
    const annotate = links.find((item) => item.submenuId === 'annotate');
    const primary = [
        sidebarItem.value,
        ...(annotate && info.viewerCapabilities.pdfMutationActions
            ? [
                  isCompactViewport.value
                      ? command(t('mobile.annotate'), 'i-ph-pen-nib', () => emit('open-annotate'), { disabled: !mutablePdf.value })
                      : annotate,
              ]
            : []),
    ];
    return [
        saveItems.value,
        primary,
        labeled(t('toolbar.scanAndOcr'), scanItems.value),
        links.filter((item) => item !== annotate),
        ...(!isCompactViewport.value ? [labeled(t('mobile.workspace'), workspaceItems.value)] : []),
    ];
});

const searchGroups = computed(() =>
    hasPdf
        ? [
              [sidebarItem.value],
              labeled(t('toolbar.scanAndOcr'), scanItems.value),
              ...sections.value.map((kind) =>
                  labeled(sectionLabels.value[kind], kind === 'file' ? [...saveItems.value, ...groups.value.file] : groups.value[kind]),
              ),
              labeled(t('mobile.workspace'), workspaceItems.value),
          ]
        : [workspaceItems.value],
);
</script>

<style scoped>
:global(.toolbar-task-menu) {
    min-inline-size: min(var(--app-toolbar-app-menu-min-width), var(--app-floating-panel-viewport-width));
}

.toolbar-task-trigger {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-md);
    padding-inline: var(--app-space-3xl);
    block-size: var(--toolbar-control-height, var(--app-toolbar-control-size));
    color: var(--app-toolbar-menu-trigger-fg);
    border-radius: var(--app-toolbar-button-radius);
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-medium);
    white-space: nowrap;
    cursor: pointer;
}

.toolbar-task-chevron {
    inline-size: var(--app-icon-size-xs);
    block-size: var(--app-icon-size-xs);
}

.toolbar-task-icon {
    inline-size: var(--app-toolbar-icon-size);
    block-size: var(--app-toolbar-icon-size);
}

.toolbar-icon-button {
    width: var(--toolbar-control-height, var(--app-toolbar-control-size));
    height: var(--toolbar-control-height, var(--app-toolbar-control-size));
    border: 1px solid transparent;
    border-radius: var(--app-toolbar-button-radius);
    color: var(--app-toolbar-control-inactive-fg);
}

.toolbar-icon-button:hover,
.toolbar-task-trigger:hover {
    background: var(--app-toolbar-control-hover-bg);
    color: var(--app-toolbar-control-hover-fg);
}

.toolbar-task-trigger.is-active,
.toolbar-task-trigger[aria-expanded='true'],
.toolbar-icon-button[aria-expanded='true'] {
    background: var(--app-toolbar-control-active-bg);
    color: var(--app-primary);
}

.toolbar-icon-button:focus-visible,
.toolbar-task-trigger:focus-visible {
    outline: var(--app-hairline-height) solid var(--app-toolbar-focus-ring);
    outline-offset: calc(-1 * var(--app-hairline-height));
}

.toolbar-popover-trigger {
    display: inline-flex;
}

html[data-shell-layout='compact'] .toolbar-popover-trigger :deep(.toolbar-icon-button) {
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
}

@container (width < 34em) {
    .toolbar-task-icon {
        display: none;
    }
}
</style>
