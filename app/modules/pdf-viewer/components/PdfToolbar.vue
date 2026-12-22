<template>
    <header
        class="toolbar"
        :data-has-document="hasPdf ? 'true' : 'false'"
        role="toolbar"
        :aria-label="t('toolbar.readerToolbar')"
    >
        <span
            v-if="!hasPdf"
            class="toolbar-title"
            >{{ t('app.title') }}</span
        >
        <div class="toolbar-section toolbar-left">
            <span
                class="toolbar-collapsible"
                data-collapse-at="edges"
            >
                <ToolbarButton
                    v-if="isCommandInline('toggle-sidebar')"
                    :icon="getReaderCommandToolbarIcon('toggle-sidebar')"
                    :active="showSidebar"
                    :tooltip="t('toolbar.toggleSidebar')"
                    :shortcut="shortcutLabels.toggleSidebar"
                    :disabled="!hasInteractiveDocument || canToggleSidebar === false"
                    @click="handleToolbarCommand('toggle-sidebar')"
                />
                <ToolbarButton
                    icon="ph:magnifying-glass"
                    :tooltip="t('menu.find')"
                    :shortcut="shortcutLabels.search"
                    :disabled="!hasInteractiveDocument"
                    @click="emit('open-search')"
                />
            </span>

            <div
                v-if="showFileActionsCluster"
                data-collapse-at="file"
                class="toolbar-cluster"
            >
                <div class="toolbar-action toolbar-action--save">
                    <ToolbarSaveSplitButton
                        v-if="isCommandInline('save')"
                        :save-tooltip="saveLabel ?? t('toolbar.save')"
                        :save-shortcut="shortcutLabels.save"
                        :save-as-shortcut="shortcutLabels.saveAs"
                        :save-disabled="isSaveCommandDisabled"
                        :save-as-disabled="isSaveAsCommandDisabled"
                        :is-saving="isSaving"
                        :is-saving-as="isSavingAs"
                        @save="handleToolbarCommand('save')"
                        @save-as="handleToolbarCommand('save-as')"
                    />
                </div>
                <div class="toolbar-action toolbar-action--print">
                    <ToolbarButton
                        v-if="isCommandInline('print')"
                        :icon="getReaderCommandToolbarIcon('print')"
                        :tooltip="t('toolbar.print')"
                        :shortcut="shortcutLabels.print"
                        :disabled="isPrintCommandDisabled"
                        @click="handleToolbarCommand('print')"
                    />
                </div>
            </div>

            <div
                v-if="showHistoryCluster"
                data-collapse-at="history"
                class="toolbar-cluster"
                :class="{ 'is-history-empty': !canUndo && !canRedo }"
            >
                <div class="toolbar-action toolbar-action--undo">
                    <ToolbarButton
                        v-if="isCommandInline('undo')"
                        :icon="getReaderCommandToolbarIcon('undo')"
                        :tooltip="t('toolbar.undo')"
                        :shortcut="shortcutLabels.undo"
                        :disabled="isUndoCommandDisabled"
                        @click="handleToolbarCommand('undo')"
                    />
                </div>
                <div class="toolbar-action toolbar-action--redo">
                    <ToolbarButton
                        v-if="isCommandInline('redo')"
                        :icon="getReaderCommandToolbarIcon('redo')"
                        :tooltip="t('toolbar.redo')"
                        :shortcut="shortcutLabels.redo"
                        :disabled="isRedoCommandDisabled"
                        @click="handleToolbarCommand('redo')"
                    />
                </div>
            </div>
        </div>

        <div class="toolbar-section toolbar-center">
            <div
                v-if="showNavigationHistoryCluster"
                class="toolbar-nav-history app-toolbar-group"
                :class="{ 'is-history-empty': !canNavigateBack && !canNavigateForward }"
            >
                <div
                    v-if="isCommandInline('navigate-back')"
                    class="toolbar-nav-history-item"
                >
                    <ToolbarButton
                        :icon="getReaderCommandToolbarIcon('navigate-back')"
                        :tooltip="t('toolbar.navigateBack')"
                        :shortcut="shortcutLabels.navigateBack"
                        :disabled="isNavigateBackCommandDisabled"
                        variant="segmented"
                        @click="handleToolbarCommand('navigate-back')"
                    />
                </div>
                <div
                    v-if="isCommandInline('navigate-forward')"
                    class="toolbar-nav-history-item"
                >
                    <ToolbarButton
                        :icon="getReaderCommandToolbarIcon('navigate-forward')"
                        :tooltip="t('toolbar.navigateForward')"
                        :shortcut="shortcutLabels.navigateForward"
                        :disabled="isNavigateForwardCommandDisabled"
                        variant="segmented"
                        @click="handleToolbarCommand('navigate-forward')"
                    />
                </div>
            </div>

            <div class="toolbar-inline-group">
                <slot
                    v-if="isCommandInline('page-navigation')"
                    name="page-dropdown"
                />
            </div>

            <div class="toolbar-inline-group">
                <slot
                    v-if="isCommandInline('zoom')"
                    name="zoom-dropdown"
                />
            </div>

            <div
                data-collapse-at="fit"
                class="toolbar-button-group toolbar-button-group--fit"
            >
                <div
                    v-if="isCommandInline('fit-width')"
                    class="toolbar-group-item"
                >
                    <ToolbarButton
                        :icon="getReaderCommandToolbarIcon('fit-width')"
                        :active="isFitWidthActive"
                        :tooltip="t('zoom.fitWidth')"
                        :shortcut="shortcutLabels.fitWidth"
                        :disabled="!hasInteractiveDocument"
                        @click="handleToolbarCommand('fit-width')"
                    />
                </div>
                <div
                    v-if="isCommandInline('fit-height')"
                    class="toolbar-group-item"
                >
                    <ToolbarButton
                        :icon="getReaderCommandToolbarIcon('fit-height')"
                        :active="isFitHeightActive"
                        :tooltip="t('zoom.fitHeight')"
                        :shortcut="shortcutLabels.fitHeight"
                        :disabled="!hasInteractiveDocument"
                        @click="handleToolbarCommand('fit-height')"
                    />
                </div>
                <div
                    v-if="isCommandInline('continuous-scroll')"
                    class="toolbar-group-item"
                    data-collapse-at="scroll"
                >
                    <ToolbarButton
                        :icon="getReaderCommandToolbarIcon('continuous-scroll')"
                        :active="continuousScroll"
                        :tooltip="t('zoom.continuousScroll')"
                        :disabled="!hasInteractiveDocument || !canToggleContinuousScroll"
                        @click="handleToolbarCommand('toggle-continuous-scroll')"
                    />
                </div>
            </div>
        </div>

        <div class="toolbar-section toolbar-right">
            <div
                data-collapse-at="interaction"
                class="toolbar-button-group toolbar-button-group--interaction"
            >
                <div
                    v-if="isCommandInline('drag-mode')"
                    class="toolbar-group-item toolbar-group-item--drag-mode"
                >
                    <ToolbarButton
                        :icon="getReaderCommandToolbarIcon('drag-mode')"
                        :active="dragMode && !isAuthoringAnnotationTool(annotationTool)"
                        :tooltip="t('zoom.handTool')"
                        :disabled="!hasInteractiveDocument"
                        @click="handleToolbarCommand('enable-drag')"
                    />
                </div>
                <div
                    v-if="isCommandInline('text-select')"
                    class="toolbar-group-item toolbar-group-item--text-select"
                >
                    <ToolbarButton
                        :icon="getReaderCommandToolbarIcon('text-select')"
                        :active="!dragMode && !isAuthoringAnnotationTool(annotationTool)"
                        :tooltip="t('zoom.textSelect')"
                        :disabled="!hasInteractiveDocument"
                        @click="handleToolbarCommand('disable-drag')"
                    />
                </div>
                <div
                    v-if="isCommandInline('quick-note')"
                    class="toolbar-group-item toolbar-group-item--quick-note"
                >
                    <ToolbarButton
                        :icon="getReaderCommandToolbarIcon('quick-note')"
                        :active="annotationTool === 'note'"
                        :tooltip="annotationTool === 'note' ? t('annotations.placeHint') : t('annotations.stickyDescription')"
                        :disabled="isPdfEditCommandDisabled"
                        @click="handleToolbarCommand('quick-note')"
                    />
                </div>
            </div>
            <div
                data-collapse-at="interaction"
                class="toolbar-separator"
            />
            <!-- The window owns these dropdowns and the searchable directory
                 that runs the same commands when the row contracts. -->
            <div
                id="editor-global-reader-tasks"
                class="toolbar-cluster"
                data-collapse-at="tasks"
            />
            <div
                data-collapse-at="tasks"
                class="toolbar-separator"
            />
            <div class="toolbar-cluster">
                <span
                    v-if="hasPdf"
                    class="toolbar-collapsible"
                    data-collapse-at="edges"
                >
                    <ToolbarButton
                        v-if="isCommandInline('fullscreen')"
                        :icon="isFullscreen ? 'ph:corners-in' : getReaderCommandToolbarIcon('fullscreen')"
                        :tooltip="t('toolbar.fullscreen')"
                        :active="isFullscreen"
                        :disabled="!hasInteractiveDocument || !fullscreenSupported"
                        @click="handleToolbarCommand('toggle-fullscreen')"
                    />
                </span>
                <span
                    v-if="!isBrowserRuntime"
                    class="toolbar-collapsible"
                    data-collapse-at="edges"
                >
                    <AssistantToolbarToggle />
                    <ToolbarButton
                        v-if="isCommandInline('settings')"
                        :icon="getReaderCommandToolbarIcon('settings')"
                        :tooltip="t('toolbar.settings')"
                        @click="handleToolbarCommand('open-settings')"
                    />
                </span>
            </div>
        </div>
        <slot name="persistent-actions" />
    </header>
</template>

<script setup lang="ts">
import { isAuthoringAnnotationTool } from '@app/modules/pdf-viewer/engine/annotations/annotationRules';
import type { TAnnotationTool } from '@app/types/annotations';
import ToolbarButton from '@app/components/ToolbarButton.vue';
import ToolbarSaveSplitButton from '@app/components/toolbar/ToolbarSaveSplitButton.vue';
import { AssistantToolbarToggle } from '@app/modules/agent-panel/public/component-exports/assistantToolbarToggle';
import { useShortcutLabels } from '@app/constants/shortcuts';
import { useRuntimeEnvironment } from '@app/composables/useRuntimeEnvironment';
import { getReaderCommandToolbarIcon } from '@app/utils/readerCommandIcons';
import { isReaderPrintCommandDisabled } from '@app/utils/isReaderPrintCommandDisabled';
import { isReaderCommandInline, type TReaderCommandId, type IReaderCommandSurface } from '@app/utils/readerCommandSurface';

const {
    hasPdf,
    surface = undefined,
    documentBusy = false,
    mutationLocked = false,
    isOpeningDocument = false,
    isFullscreen = false,
    fullscreenSupported = true,
    canPrint = true,
    canSave,
    canSaveAs = true,
    saveLabel,
    canUndo,
    canRedo,
    canNavigateBack = false,
    canNavigateForward = false,
    canToggleContinuousScroll = true,
    isAnySaving,
    isHistoryBusy,
    isPreparingPrint = false,
    isDjvuMode = false,
} = defineProps<{
    hasPdf: boolean;
    documentBusy?: boolean;
    /** A job owns the document: commands that change it are off, reading commands stay on. */
    mutationLocked?: boolean;
    isFullscreen?: boolean;
    fullscreenSupported?: boolean;
    canToggleSidebar?: boolean;
    canPrint?: boolean;
    canSaveAs?: boolean;
    canToggleContinuousScroll?: boolean;
    saveLabel?: string | undefined;
    canSave: boolean;
    canUndo: boolean;
    canRedo: boolean;
    canNavigateBack?: boolean;
    canNavigateForward?: boolean;
    isSaving: boolean;
    isSavingAs: boolean;
    isAnySaving: boolean;
    isHistoryBusy: boolean;
    isOpeningDocument?: boolean;
    isPreparingPrint?: boolean;
    isFitWidthActive: boolean;
    isFitHeightActive: boolean;
    continuousScroll: boolean;
    showSidebar: boolean;
    dragMode: boolean;
    annotationTool: TAnnotationTool;
    isDjvuMode?: boolean;
    surface?: IReaderCommandSurface;
}>();

const emit = defineEmits<{
    'open-settings': [];
    'open-search': [];
    save: [];
    'save-as': [];
    print: [];
    undo: [];
    redo: [];
    'navigate-back': [];
    'navigate-forward': [];
    'toggle-sidebar': [];
    'fit-width': [];
    'fit-height': [];
    'toggle-continuous-scroll': [];
    'enable-drag': [];
    'disable-drag': [];
    'quick-note': [];
    'toggle-fullscreen': [];
}>();

type TToolbarCommand =
    | 'open-settings'
    | 'save'
    | 'save-as'
    | 'print'
    | 'undo'
    | 'redo'
    | 'navigate-back'
    | 'navigate-forward'
    | 'toggle-sidebar'
    | 'fit-width'
    | 'fit-height'
    | 'toggle-continuous-scroll'
    | 'enable-drag'
    | 'disable-drag'
    | 'quick-note'
    | 'toggle-fullscreen';

const { t } = useTypedI18n();

const shortcutLabels = useShortcutLabels();
const hasInteractiveDocument = computed(() => hasPdf && !documentBusy && !isOpeningDocument);
const isDocumentWorkDisabled = computed(() => !hasInteractiveDocument.value || isAnySaving || isHistoryBusy || mutationLocked);
const isPdfOnlyCommandDisabled = computed(() => !hasInteractiveDocument.value || isDjvuMode);
const isPdfEditCommandDisabled = computed(() => isPdfOnlyCommandDisabled.value || mutationLocked);
const isPdfMutationDisabled = computed(() => isDocumentWorkDisabled.value || isDjvuMode);
const isSaveCommandDisabled = computed(() => isPdfMutationDisabled.value || !canSave);
const isSaveAsCommandDisabled = computed(() => isPdfMutationDisabled.value || !canSaveAs);
const isUndoCommandDisabled = computed(() => isPdfMutationDisabled.value || !canUndo);
const isRedoCommandDisabled = computed(() => isPdfMutationDisabled.value || !canRedo);
const isNavigateBackCommandDisabled = computed(() => !hasInteractiveDocument.value || !canNavigateBack);
const isNavigateForwardCommandDisabled = computed(() => !hasInteractiveDocument.value || !canNavigateForward);
const isPrintCommandDisabled = computed(() =>
    isReaderPrintCommandDisabled({
        hasInteractiveDocument: hasInteractiveDocument.value && !mutationLocked,
        canPrint,
        isPreparingPrint,
        isAnySaving,
        isHistoryBusy,
    }),
);
const showFileActionsCluster = computed(() => isCommandInline('save') || isCommandInline('print'));
const showHistoryCluster = computed(() => isCommandInline('undo') || isCommandInline('redo'));
const showNavigationHistoryCluster = computed(() => isCommandInline('navigate-back') || isCommandInline('navigate-forward'));
const { isBrowserRuntime } = useRuntimeEnvironment();

const toolbarCommandHandlers = {
    'open-settings': () => emit('open-settings'),
    save: () => emit('save'),
    'save-as': () => emit('save-as'),
    print: () => emit('print'),
    undo: () => emit('undo'),
    redo: () => emit('redo'),
    'navigate-back': () => emit('navigate-back'),
    'navigate-forward': () => emit('navigate-forward'),
    'toggle-sidebar': () => emit('toggle-sidebar'),
    'fit-width': () => emit('fit-width'),
    'fit-height': () => emit('fit-height'),
    'toggle-continuous-scroll': () => emit('toggle-continuous-scroll'),
    'enable-drag': () => emit('enable-drag'),
    'disable-drag': () => emit('disable-drag'),
    'quick-note': () => emit('quick-note'),
    'toggle-fullscreen': () => emit('toggle-fullscreen'),
} satisfies Record<TToolbarCommand, () => void>;

function isCommandInline(command: TReaderCommandId) {
    return isReaderCommandInline(surface, command);
}

function handleToolbarCommand(command: TToolbarCommand) {
    toolbarCommandHandlers[command]();
}
</script>

<style scoped>
.toolbar {
    display: flex;
    align-items: center;
    padding-block: var(--app-toolbar-padding-block);

    /* The window's row drops the padding of an edge that meets its Menu or More tools cell. */
    padding-inline: var(--toolbar-padding-inline-start, var(--app-space-7xl)) var(--toolbar-padding-inline-end, var(--app-space-7xl));
    border-bottom: 1px solid var(--app-toolbar-border);
    background: var(--app-toolbar-bg);
    white-space: nowrap;
    overflow: visible;
    position: relative;
    z-index: var(--app-z-local-sticky);
    transition:
        background-color var(--app-transition-standard),
        border-color var(--app-transition-standard);
    container-type: inline-size;

    /* Container queries in em count toolbar controls, including the taller
       touch targets and the user's UI scale. Reset type on the sections. */
    font-size: var(--app-toolbar-control-size);

    --toolbar-control-height: var(--app-toolbar-control-size, 2.25rem);
    --toolbar-micro-gap: var(--app-toolbar-group-gap);
    --toolbar-cluster-gap: var(--app-toolbar-section-gap);
}

.toolbar-section {
    display: flex;
    align-items: center;
    gap: var(--toolbar-cluster-gap);
    font-size: var(--app-text-size-body);
    min-width: max-content;
}

.toolbar-left {
    min-width: max-content;

    /* The gap the Menu had before this section's controls inside the toolbar. */
    padding-inline-start: var(--toolbar-menu-gap-start, 0);
}

.toolbar-center {
    --pdf-toolbar-page-field-width: 8rem;

    margin-inline: auto;
    min-width: max-content;
    gap: var(--toolbar-cluster-gap);
    overflow: visible;
}

.toolbar-right {
    min-width: max-content;

    /* The gap More tools had after this section's controls inside the toolbar. */
    padding-inline-end: var(--toolbar-menu-gap-end, 0);
}

.toolbar-action {
    display: flex;
    align-items: center;
    flex-shrink: 0;
}

.toolbar-separator {
    width: var(--app-divider-width);
    height: var(--app-space-15xl);
    background: var(--app-toolbar-separator);
    flex-shrink: 0;
}

.toolbar-separator:first-child,
.toolbar-separator:last-child,
.toolbar-separator + .toolbar-separator {
    display: none;
}

.toolbar-button-group {
    display: flex;
    align-items: center;
    gap: var(--toolbar-micro-gap);
    flex-shrink: 0;
    min-width: max-content;
}

.toolbar-cluster {
    display: flex;
    align-items: center;
    gap: var(--toolbar-micro-gap);
    flex-shrink: 0;
    min-width: max-content;
}

.toolbar-group-item {
    display: flex;
}

.toolbar-inline-group {
    display: flex;
    align-items: center;
    gap: var(--toolbar-micro-gap);
    flex-shrink: 0;
    min-width: max-content;
}

.toolbar-nav-history {
    flex-shrink: 0;
    min-width: max-content;
}

/* Keep the page and zoom controls in place when a first edit or link
   creates history. Edit and View still list the inactive commands. */
.is-history-empty {
    visibility: hidden;
}

.toolbar-title {
    flex: 1;
    min-inline-size: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    padding-inline-start: var(--toolbar-menu-gap-start, var(--app-space-sm));
    font-family: var(--app-font-display);
    font-size: var(--app-text-size-title-lg);
    font-weight: normal;
    color: var(--app-text);
}

.toolbar-collapsible {
    display: contents;
}

.toolbar[data-has-document='false'] :is(.toolbar-left, .toolbar-center, [data-collapse-at='interaction'], [data-collapse-at='tasks']) {
    display: none;
}

/* Keep page and zoom in the middle. Groups drop as a unit, with every
   document action still available by name in More tools. */
@container (width < 38em) {
    .toolbar-nav-history {
        display: none;
    }

    .toolbar-center {
        --pdf-toolbar-page-field-width: 5.75rem;
        --pdf-toolbar-zoom-display-width: 5.25rem;
    }
}

@container (width < 36em) {
    [data-collapse-at='scroll'] {
        display: none;
    }
}

@container (width < 34em) {
    [data-collapse-at='fit'] {
        display: none;
    }
}

@container (width < 31em) {
    [data-collapse-at='interaction'] {
        display: none;
    }
}

/* Desktop also keeps Assistant and Settings at the end of this row.
   Move the task menus into More tools before giving up Undo and Redo. */
@container (width < 28.5em) {
    html[data-shell-runtime='desktop'] [data-collapse-at='tasks'] {
        display: none;
    }
}

@container (width < 26.5em) {
    [data-collapse-at='tasks'] {
        display: none;
    }
}

@container (width < 22em) {
    [data-collapse-at='history'] {
        display: none;
    }
}

@container (width < 20em) {
    [data-collapse-at='file'] {
        display: none;
    }
}

@container (width < 17em) {
    .toolbar-center {
        --pdf-toolbar-zoom-step-display: none;
        --pdf-toolbar-zoom-display-width: 4.5rem;
        --pdf-toolbar-zoom-display-radius: var(--app-toolbar-segmented-inner-radius);
    }
}

@container (max-width: 520px) {
    .toolbar-center {
        --pdf-toolbar-page-field-width: 4.5rem;
    }
}

@container (width < 15em) {
    .toolbar[data-has-document='true'] [data-collapse-at='edges'] {
        display: none;
    }

    .toolbar-left,
    .toolbar-right {
        padding-inline: 0;
    }

    .toolbar-center {
        flex: 1 1 auto;
        flex-wrap: wrap;
        justify-content: center;
        min-width: 0;
    }
}
</style>
