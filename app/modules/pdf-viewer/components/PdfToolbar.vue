<template>
    <header
        class="toolbar"
        :data-toolbar-layout="toolbarLayout"
        :data-has-document="hasPdf ? 'true' : 'false'"
        role="toolbar"
        :aria-label="t('toolbar.readerToolbar')"
    >
        <span
            class="toolbar-collapse-probe"
            aria-hidden="true"
        />
        <div class="toolbar-section toolbar-left">
            <span
                class="toolbar-collapsible"
                data-collapse-at="8"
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
            </span>

            <div
                v-if="showFileActionsCluster"
                data-collapse-at="6"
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
                data-collapse-at="5"
                class="toolbar-cluster"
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
                data-collapse-at="2"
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
                    class="toolbar-group-item toolbar-group-item--continuous-scroll"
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

            <div
                data-collapse-at="4"
                class="toolbar-separator"
            />

            <div
                data-collapse-at="4"
                class="toolbar-button-group toolbar-button-group--interaction"
            >
                <div
                    v-if="isCommandInline('quick-note')"
                    class="toolbar-group-item toolbar-group-item--quick-note"
                >
                    <ToolbarButton
                        :icon="getReaderCommandToolbarIcon('quick-note')"
                        :active="isPlacingPageNote"
                        :tooltip="isPlacingPageNote ? t('annotations.placeHint') : t('annotations.stickyDescription')"
                        :disabled="isPdfEditCommandDisabled"
                        @click="handleToolbarCommand('quick-note')"
                    />
                </div>
                <div
                    v-if="isCommandInline('drag-mode')"
                    class="toolbar-group-item toolbar-group-item--drag-mode"
                >
                    <ToolbarButton
                        :icon="getReaderCommandToolbarIcon('drag-mode')"
                        :active="dragMode && !isPlacingPageNote"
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
                        :active="!dragMode && !isPlacingPageNote"
                        :tooltip="t('zoom.textSelect')"
                        :disabled="!hasInteractiveDocument"
                        @click="handleToolbarCommand('disable-drag')"
                    />
                </div>
            </div>
        </div>

        <div class="toolbar-section toolbar-right">
            <div
                v-if="showRegionToolsCluster"
                data-collapse-at="3"
                class="toolbar-cluster"
            >
                <div class="toolbar-action toolbar-action--capture-region">
                    <ToolbarButton
                        v-if="isCommandInline('capture-region')"
                        :icon="getReaderCommandToolbarIcon('capture-region')"
                        :active="isCapturingRegion"
                        :tooltip="t('toolbar.captureRegion')"
                        :disabled="isPdfOnlyCommandDisabled"
                        @click="handleToolbarCommand('capture-region')"
                    />
                </div>
                <div class="toolbar-action toolbar-action--crop">
                    <ToolbarButton
                        v-if="isCommandInline('crop')"
                        :icon="getReaderCommandToolbarIcon('crop')"
                        :active="isCropSelecting"
                        :tooltip="t('toolbar.crop')"
                        :disabled="isPdfEditCommandDisabled"
                        @click="handleToolbarCommand('crop')"
                    />
                </div>
            </div>

            <div
                v-if="showDocumentToolsCluster"
                data-collapse-at="1"
                class="toolbar-cluster"
            >
                <div
                    v-if="isCommandInline('scan-cleanup')"
                    class="toolbar-action toolbar-action--scan-cleanup"
                >
                    <slot name="scan-cleanup" />
                </div>
                <div
                    v-if="isCommandInline('ocr')"
                    class="toolbar-action toolbar-action--ocr"
                >
                    <slot name="ocr" />
                </div>
                <div class="toolbar-action toolbar-action--text-review">
                    <ToolbarButton
                        v-if="isCommandInline('toggle-text-review')"
                        :icon="getReaderCommandToolbarIcon('toggle-text-review')"
                        :active="showTextReview"
                        :tooltip="t('textReview.title')"
                        :disabled="!hasInteractiveDocument || !canReviewText"
                        @click="handleToolbarCommand('toggle-text-review')"
                    />
                </div>
                <div class="toolbar-action toolbar-action--export-docx">
                    <ToolbarButton
                        v-if="isCommandInline('export-docx')"
                        :icon="getReaderCommandToolbarIcon('export-docx')"
                        :loading="isExportingDocx"
                        :tooltip="t('toolbar.exportDocx')"
                        :shortcut="shortcutLabels.exportDocx"
                        :disabled="isExportDocxCommandDisabled"
                        @click="handleToolbarCommand('export-docx')"
                    />
                </div>
            </div>

            <div
                data-collapse-at="1"
                class="toolbar-separator"
            />

            <div class="toolbar-cluster">
                <span
                    class="toolbar-collapsible"
                    data-collapse-at="8"
                >
                    <ToolbarButton
                        v-if="isCommandInline('fullscreen')"
                        :icon="isFullscreen ? 'ph:corners-in' : getReaderCommandToolbarIcon('fullscreen')"
                        :tooltip="t('toolbar.fullscreen')"
                        :active="isFullscreen"
                        :disabled="!hasInteractiveDocument || !fullscreenSupported"
                        @click="handleToolbarCommand('toggle-fullscreen')"
                    />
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
import ToolbarButton from '@app/components/ToolbarButton.vue';
import ToolbarSaveSplitButton from '@app/components/toolbar/ToolbarSaveSplitButton.vue';
import { AssistantToolbarToggle } from '@app/modules/agent-panel/public/component-exports/assistantToolbarToggle';
import { useShortcutLabels } from '@app/constants/shortcuts';
import { useRuntimeEnvironment } from '@app/composables/useRuntimeEnvironment';
import { useAssistantPanel } from '@app/composables/useAssistantPanel';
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
    canExportDocx,
    canToggleContinuousScroll = true,
    isAnySaving,
    isHistoryBusy,
    isExportingDocx,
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
    saveLabel?: string | undefined;
    canToggleContinuousScroll?: boolean;
    canSave: boolean;
    canUndo: boolean;
    canRedo: boolean;
    canNavigateBack?: boolean;
    canNavigateForward?: boolean;
    canExportDocx: boolean;
    isSaving: boolean;
    isSavingAs: boolean;
    isAnySaving: boolean;
    isHistoryBusy: boolean;
    isExportingDocx: boolean;
    isOpeningDocument?: boolean;
    isPreparingPrint?: boolean;
    isFitWidthActive: boolean;
    isFitHeightActive: boolean;
    showSidebar: boolean;
    showTextReview?: boolean;
    canReviewText?: boolean;
    dragMode: boolean;
    isCapturingRegion: boolean;
    isCropSelecting: boolean;
    isPlacingPageNote: boolean;
    continuousScroll: boolean;
    isDjvuMode?: boolean;
    surface?: IReaderCommandSurface;
}>();

const emit = defineEmits<{
    'open-settings': [];
    save: [];
    'save-as': [];
    print: [];
    'export-docx': [];
    undo: [];
    redo: [];
    'navigate-back': [];
    'navigate-forward': [];
    'toggle-text-review': [];
    'toggle-sidebar': [];
    'fit-width': [];
    'fit-height': [];
    'toggle-continuous-scroll': [];
    'enable-drag': [];
    'disable-drag': [];
    'capture-region': [];
    crop: [];
    'quick-note': [];
    'toggle-fullscreen': [];
}>();

type TToolbarCommand =
    | 'open-settings'
    | 'save'
    | 'save-as'
    | 'print'
    | 'export-docx'
    | 'undo'
    | 'redo'
    | 'navigate-back'
    | 'navigate-forward'
    | 'toggle-text-review'
    | 'toggle-sidebar'
    | 'fit-width'
    | 'fit-height'
    | 'toggle-continuous-scroll'
    | 'enable-drag'
    | 'disable-drag'
    | 'capture-region'
    | 'crop'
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
const isExportDocxCommandDisabled = computed(() => isExportingDocx || isDocumentWorkDisabled.value || !canExportDocx);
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
const showRegionToolsCluster = computed(() => isCommandInline('capture-region') || isCommandInline('crop'));
const showDocumentToolsCluster = computed(
    () =>
        isCommandInline('scan-cleanup') ||
        isCommandInline('ocr') ||
        isCommandInline('toggle-text-review') ||
        isCommandInline('export-docx'),
);
// The toolbar's container queries decide which groups it shows, so the
// prerendered page already has the final layout. The window's More tools
// lists what they hid; it reads the tier those queries set on the probe.
const { isBrowserRuntime } = useRuntimeEnvironment();
const { isEnabled: isAssistantToggleShown } = useAssistantPanel();
const toolbarLayout = computed(() => {
    if (isBrowserRuntime.value) {
        return 'browser';
    }
    return isAssistantToggleShown.value ? 'desktop-assistant' : 'desktop';
});

const toolbarCommandHandlers = {
    'open-settings': () => emit('open-settings'),
    save: () => emit('save'),
    'save-as': () => emit('save-as'),
    print: () => emit('print'),
    'export-docx': () => emit('export-docx'),
    undo: () => emit('undo'),
    redo: () => emit('redo'),
    'navigate-back': () => emit('navigate-back'),
    'navigate-forward': () => emit('navigate-forward'),
    'toggle-text-review': () => emit('toggle-text-review'),
    'toggle-sidebar': () => emit('toggle-sidebar'),
    'fit-width': () => emit('fit-width'),
    'fit-height': () => emit('fit-height'),
    'toggle-continuous-scroll': () => emit('toggle-continuous-scroll'),
    'enable-drag': () => emit('enable-drag'),
    'disable-drag': () => emit('disable-drag'),
    'capture-region': () => emit('capture-region'),
    crop: () => emit('crop'),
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
/*
 * Toolbar layout
 * ──────────────
 * All interactive controls share --toolbar-control-height (2rem / 32px).
 *
 * Two button types:
 *   1. ToolbarButton — wraps AppButton and handles sizing, hover, focus,
 *      disabled, active, loading and segmented styles.
 *   2. Zoom/Page controls — composite widgets in their own components, using
 *      ToolbarButton for icon buttons and native elements for displays/inputs.
 */
.toolbar {
    display: flex;
    align-items: center;
    padding-block: var(--app-space-3xl);

    /* The window's row drops the padding of an edge that meets its Menu or More tools cell. */
    padding-inline: var(--toolbar-padding-inline-start, var(--app-space-7xl)) var(--toolbar-padding-inline-end, var(--app-space-7xl));
    border-bottom: 1px solid var(--app-toolbar-border);
    border-top: 1px solid var(--app-toolbar-border);
    background: var(--app-toolbar-bg);
    white-space: nowrap;
    overflow: visible;
    position: relative;
    z-index: var(--app-z-local-sticky);
    transition:
        background-color var(--app-transition-standard),
        border-color var(--app-transition-standard);
    container-type: inline-size;

    --toolbar-control-height: var(--app-toolbar-control-size, 2.25rem);
    --toolbar-micro-gap: var(--app-toolbar-group-gap);
    --toolbar-cluster-gap: var(--app-toolbar-section-gap);
}

.toolbar-section {
    display: flex;
    align-items: center;
    gap: var(--toolbar-cluster-gap);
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

@container (max-width: 520px) {
    .toolbar-center {
        --pdf-toolbar-page-field-width: 4.5rem;
    }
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

.toolbar-action--ocr,
.toolbar-action--scan-cleanup {
    inline-size: var(--toolbar-control-height, var(--app-toolbar-control-size));
    min-inline-size: var(--toolbar-control-height, var(--app-toolbar-control-size));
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

/*
 * Collapse tiers
 * ──────────────
 * The toolbar's own width decides which groups it shows, so the prerendered
 * page paints the layout the live page keeps. An element marked
 * data-collapse-at="N" is hidden from tier N on; the probe carries the tier
 * for the window's More tools, which lists what is hidden. Each threshold is the
 * widest content of the tier below it (desktop scan cleanup, the assistant
 * toggle, four-digit page counts) and keeps the tiers in rem, so they follow
 * the UI scale.
 */
.toolbar-collapsible {
    display: contents;
}

.toolbar-collapse-probe {
    position: absolute;
    width: 0;
    height: 0;
    overflow: hidden;
    pointer-events: none;

    --toolbar-collapse-tier: 0;
    --toolbar-nav-history-collapsed: 0;
}

/* Widest content of the tier below each threshold, plus headroom for longer
   locale labels, measured at UI scale 1 with a four-digit page count:
   browser 1281/1190/1070/859/577 px when the toolbar held the Menu (85 px)
   and More tools (36 px), which now sit beside it in the window's row, so
   those widths are subtracted; desktop held only More tools. The sections'
   gaps beside them stay in the toolbar. Scan cleanup at tier 0 measures
   1212 px in the browser. The assistant toggle adds 38 px to tiers 0-7.
   Each tier sheds one cluster so resizing does not empty large stretches of
   the bar at once: region tools (Screenshot/Crop, 82 px) at tier 3,
   interaction tools (Note/Hand/Select, 129 px) at tier 4, Undo/Redo (82 px)
   at tier 5, Save/Print (96 px) at tier 6, and zoom steps at tier 7. */

/* Back/Forward (5.125rem) collapses first. While the document tools
   still fit, reclaim the Text Review button's space from the two fields.
   Each layout then sheds tiers 1-8 at its own widths. */

/* browser layout */
@container (77.125rem < width <= 84.625rem) {
    .toolbar[data-toolbar-layout='browser'] .toolbar-center {
        --pdf-toolbar-page-field-width: 5.75rem;
        --pdf-toolbar-zoom-display-width: 5.25rem;
    }
}

@container (width <= 84.625rem) {
    .toolbar[data-toolbar-layout='browser'] {
        .toolbar-collapse-probe {
            --toolbar-nav-history-collapsed: 1;
        }

        .toolbar-nav-history {
            display: none;
        }
    }
}

@container (width <= 77.125rem) {
    .toolbar[data-toolbar-layout='browser'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 1;
        }

        [data-collapse-at='1'] {
            display: none;
        }
    }
}

@container (width <= 67.9375rem) {
    .toolbar[data-toolbar-layout='browser'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 2;
        }

        [data-collapse-at='2'] {
            display: none;
        }
    }
}

@container (width <= 60.4375rem) {
    .toolbar[data-toolbar-layout='browser'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 3;
        }

        [data-collapse-at='3'] {
            display: none;
        }
    }
}

@container (width <= 55.3125rem) {
    .toolbar[data-toolbar-layout='browser'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 4;
        }

        [data-collapse-at='4'] {
            display: none;
        }
    }
}

@container (width <= 46.9375rem) {
    .toolbar[data-toolbar-layout='browser'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 5;
        }

        [data-collapse-at='5'] {
            display: none;
        }
    }
}

@container (width <= 41.8125rem) {
    .toolbar[data-toolbar-layout='browser'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 6;
        }

        [data-collapse-at='6'] {
            display: none;
        }
    }
}

@container (width <= 35.8125rem) {
    .toolbar[data-toolbar-layout='browser'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 7;
        }

        [data-collapse-at='7'] {
            display: none;
        }

        .toolbar-center {
            --pdf-toolbar-zoom-step-display: none;
            --pdf-toolbar-zoom-display-width: 4.5rem;
            --pdf-toolbar-zoom-display-radius: var(--app-toolbar-segmented-inner-radius);
        }
    }
}

@container (width <= 29.9375rem) {
    .toolbar[data-toolbar-layout='browser'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 8;
        }

        [data-collapse-at='8'] {
            display: none;
        }

        /* Menu and More tools stand alone beside the centre here. */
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

        /* A phone without a document shows no empty page and zoom
           fields; they keep their place for the document's values. */
        &[data-has-document='false'] .toolbar-center {
            visibility: hidden;
        }
    }
}

/* desktop layout */
@container (76.25rem < width <= 83.75rem) {
    .toolbar[data-toolbar-layout='desktop'] .toolbar-center {
        --pdf-toolbar-page-field-width: 5.75rem;
        --pdf-toolbar-zoom-display-width: 5.25rem;
    }
}

@container (width <= 83.75rem) {
    .toolbar[data-toolbar-layout='desktop'] {
        .toolbar-collapse-probe {
            --toolbar-nav-history-collapsed: 1;
        }

        .toolbar-nav-history {
            display: none;
        }
    }
}

@container (width <= 76.25rem) {
    .toolbar[data-toolbar-layout='desktop'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 1;
        }

        [data-collapse-at='1'] {
            display: none;
        }
    }
}

@container (width <= 68.25rem) {
    .toolbar[data-toolbar-layout='desktop'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 2;
        }

        [data-collapse-at='2'] {
            display: none;
        }
    }
}

@container (width <= 60.75rem) {
    .toolbar[data-toolbar-layout='desktop'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 3;
        }

        [data-collapse-at='3'] {
            display: none;
        }
    }
}

@container (width <= 55.625rem) {
    .toolbar[data-toolbar-layout='desktop'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 4;
        }

        [data-collapse-at='4'] {
            display: none;
        }
    }
}

@container (width <= 47.25rem) {
    .toolbar[data-toolbar-layout='desktop'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 5;
        }

        [data-collapse-at='5'] {
            display: none;
        }
    }
}

@container (width <= 42.125rem) {
    .toolbar[data-toolbar-layout='desktop'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 6;
        }

        [data-collapse-at='6'] {
            display: none;
        }
    }
}

@container (width <= 36.125rem) {
    .toolbar[data-toolbar-layout='desktop'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 7;
        }

        [data-collapse-at='7'] {
            display: none;
        }

        .toolbar-center {
            --pdf-toolbar-zoom-step-display: none;
            --pdf-toolbar-zoom-display-width: 4.5rem;
            --pdf-toolbar-zoom-display-radius: var(--app-toolbar-segmented-inner-radius);
        }
    }
}

@container (width <= 29.75rem) {
    .toolbar[data-toolbar-layout='desktop'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 8;
        }

        [data-collapse-at='8'] {
            display: none;
        }

        /* Menu and More tools stand alone beside the centre here. */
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

        /* A phone without a document shows no empty page and zoom
           fields; they keep their place for the document's values. */
        &[data-has-document='false'] .toolbar-center {
            visibility: hidden;
        }
    }
}

/* desktop-assistant layout */
@container (78.25rem < width <= 85.75rem) {
    .toolbar[data-toolbar-layout='desktop-assistant'] .toolbar-center {
        --pdf-toolbar-page-field-width: 5.75rem;
        --pdf-toolbar-zoom-display-width: 5.25rem;
    }
}

@container (width <= 85.75rem) {
    .toolbar[data-toolbar-layout='desktop-assistant'] {
        .toolbar-collapse-probe {
            --toolbar-nav-history-collapsed: 1;
        }

        .toolbar-nav-history {
            display: none;
        }
    }
}

@container (width <= 78.25rem) {
    .toolbar[data-toolbar-layout='desktop-assistant'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 1;
        }

        [data-collapse-at='1'] {
            display: none;
        }
    }
}

@container (width <= 70.75rem) {
    .toolbar[data-toolbar-layout='desktop-assistant'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 2;
        }

        [data-collapse-at='2'] {
            display: none;
        }
    }
}

@container (width <= 62.75rem) {
    .toolbar[data-toolbar-layout='desktop-assistant'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 3;
        }

        [data-collapse-at='3'] {
            display: none;
        }
    }
}

@container (width <= 57.625rem) {
    .toolbar[data-toolbar-layout='desktop-assistant'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 4;
        }

        [data-collapse-at='4'] {
            display: none;
        }
    }
}

@container (width <= 49.75rem) {
    .toolbar[data-toolbar-layout='desktop-assistant'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 5;
        }

        [data-collapse-at='5'] {
            display: none;
        }
    }
}

@container (width <= 44.625rem) {
    .toolbar[data-toolbar-layout='desktop-assistant'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 6;
        }

        [data-collapse-at='6'] {
            display: none;
        }
    }
}

@container (width <= 38.625rem) {
    .toolbar[data-toolbar-layout='desktop-assistant'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 7;
        }

        [data-collapse-at='7'] {
            display: none;
        }

        .toolbar-center {
            --pdf-toolbar-zoom-step-display: none;
            --pdf-toolbar-zoom-display-width: 4.5rem;
            --pdf-toolbar-zoom-display-radius: var(--app-toolbar-segmented-inner-radius);
        }
    }
}

@container (width <= 32.25rem) {
    .toolbar[data-toolbar-layout='desktop-assistant'] {
        .toolbar-collapse-probe {
            --toolbar-collapse-tier: 8;
        }

        [data-collapse-at='8'] {
            display: none;
        }

        /* Menu and More tools stand alone beside the centre here. */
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

        /* A phone without a document shows no empty page and zoom
           fields; they keep their place for the document's values. */
        &[data-has-document='false'] .toolbar-center {
            visibility: hidden;
        }
    }
}

/* 48 px targets replace 36 px controls. Keep collapsed commands in More
   tools using the same probe and tier definitions as the fine-pointer UI:
   the browser thresholds above scaled by 48/36. */
@media (pointer: coarse) and (width > 640px) and (height > 500px) {
    @container (102.8333333333rem < width <= 112.8333333333rem) {
        .toolbar[data-toolbar-layout='browser'] .toolbar-center {
            --pdf-toolbar-page-field-width: 5.75rem;
            --pdf-toolbar-zoom-display-width: 5.25rem;
        }
    }

    @container (width <= 112.8333333333rem) {
        .toolbar[data-toolbar-layout='browser'] {
            .toolbar-collapse-probe {
                --toolbar-nav-history-collapsed: 1;
            }

            .toolbar-nav-history {
                display: none;
            }
        }
    }

    @container (width <= 102.8333333333rem) {
        .toolbar[data-toolbar-layout='browser'] {
            .toolbar-collapse-probe {
                --toolbar-collapse-tier: 1;
            }

            [data-collapse-at='1'] {
                display: none;
            }
        }
    }

    @container (width <= 90.5833333333rem) {
        .toolbar[data-toolbar-layout='browser'] {
            .toolbar-collapse-probe {
                --toolbar-collapse-tier: 2;
            }

            [data-collapse-at='2'] {
                display: none;
            }
        }
    }

    @container (width <= 80.5833333333rem) {
        .toolbar[data-toolbar-layout='browser'] {
            .toolbar-collapse-probe {
                --toolbar-collapse-tier: 3;
            }

            [data-collapse-at='3'] {
                display: none;
            }
        }
    }

    @container (width <= 73.75rem) {
        .toolbar[data-toolbar-layout='browser'] {
            .toolbar-collapse-probe {
                --toolbar-collapse-tier: 4;
            }

            [data-collapse-at='4'] {
                display: none;
            }
        }
    }

    @container (width <= 62.5833333333rem) {
        .toolbar[data-toolbar-layout='browser'] {
            .toolbar-collapse-probe {
                --toolbar-collapse-tier: 5;
            }

            [data-collapse-at='5'] {
                display: none;
            }
        }
    }

    @container (width <= 55.75rem) {
        .toolbar[data-toolbar-layout='browser'] {
            .toolbar-collapse-probe {
                --toolbar-collapse-tier: 6;
            }

            [data-collapse-at='6'] {
                display: none;
            }
        }
    }

    @container (width <= 47.75rem) {
        .toolbar[data-toolbar-layout='browser'] {
            .toolbar-collapse-probe {
                --toolbar-collapse-tier: 7;
            }

            [data-collapse-at='7'] {
                display: none;
            }

            .toolbar-center {
                --pdf-toolbar-zoom-step-display: none;
                --pdf-toolbar-zoom-display-width: 4.5rem;
                --pdf-toolbar-zoom-display-radius: var(--app-toolbar-segmented-inner-radius);
            }
        }
    }

    @container (width <= 39.9166666667rem) {
        .toolbar[data-toolbar-layout='browser'] {
            .toolbar-collapse-probe {
                --toolbar-collapse-tier: 8;
            }

            [data-collapse-at='8'] {
                display: none;
            }

            /* Menu and More tools stand alone beside the centre here. */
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

            /* A phone without a document shows no empty page and zoom
               fields; they keep their place for the document's values. */
            &[data-has-document='false'] .toolbar-center {
                visibility: hidden;
            }
        }
    }
}
</style>
