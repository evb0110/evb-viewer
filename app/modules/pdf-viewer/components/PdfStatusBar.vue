<template>
    <footer class="status-bar">
        <div class="status-bar-file">
            <AppTooltip
                :text="showInFolderTooltip"
                :delay-duration="800"
            >
                <button
                    type="button"
                    class="status-folder-button"
                    :class="{ 'is-actionable': canShowInFolder }"
                    :disabled="!canShowInFolder"
                    :aria-label="showInFolderAriaLabel"
                    @click="onShowInFolder"
                >
                    <AppIcon
                        name="i-ph-folder-open"
                        class="status-folder-icon"
                    />
                </button>
            </AppTooltip>
            <AppTooltip
                :text="filePath"
                :delay-duration="800"
            >
                <div class="status-bar-path">
                    {{ filePath }}
                </div>
            </AppTooltip>
        </div>
        <div class="status-bar-metrics">
            <span
                v-if="fileSizeLabel"
                class="status-bar-item"
                >{{ fileSizeLabel }}</span
            >
            <!-- The zoom keeps the box of its widest value, so a zoom change never moves the size or the path. -->
            <span
                v-if="zoomLabel"
                class="status-bar-item status-bar-zoom"
                :data-zoom-widest="zoomWidestLabel"
            >
                <span class="status-bar-zoom-value">{{ zoomLabel }}</span>
            </span>
            <AppTooltip
                :text="saveDotTooltip"
                :delay-duration="800"
            >
                <button
                    type="button"
                    class="status-save-dot-button"
                    :class="[`is-${saveState}`, { 'is-actionable': canSave }]"
                    :disabled="!canSave"
                    :aria-label="saveDotAriaLabel"
                    @click="onSave"
                >
                    <AppIcon
                        :name="saveIcons[saveState]"
                        class="status-save-icon"
                        :class="{ 'app-spin': saveState === 'saving' }"
                        aria-hidden="true"
                    />
                    <span
                        v-if="saveState !== 'idle'"
                        class="status-save-label"
                        >{{ saveState === 'clean' ? t('status.saved') : saveDotAriaLabel }}</span
                    >
                </button>
            </AppTooltip>
        </div>
    </footer>
</template>

<script setup lang="ts">
import { ZOOM } from '@app/constants/pdfLayout';
import type { TSaveDotState } from '@app/types/workspaceExpose';

const saveIcons = {
    idle: 'i-ph-floppy-disk',
    clean: 'i-ph-check',
    dirty: 'i-ph-floppy-disk',
    failed: 'i-ph-warning-circle',
    saving: 'i-ph-circle-notch',
} as const satisfies Readonly<Record<TSaveDotState, string>>;

defineProps<{
    filePath: string;
    fileSizeLabel: string;
    zoomLabel: string;
    canShowInFolder: boolean;
    showInFolderTooltip: string;
    showInFolderAriaLabel: string;
    saveState: TSaveDotState;
    saveDotTooltip: string;
    saveDotAriaLabel: string;
    canSave: boolean;
}>();

const { t } = useTypedI18n();
// Digits are tabular, so the largest zoom is the widest value in every locale, wider than the unknown zoom's dash.
const zoomWidestLabel = computed(() => t('status.zoomValue', { zoom: Math.round(ZOOM.MAX * 100) }));

const emit = defineEmits<{
    showInFolder: [];
    save: [];
}>();

function onShowInFolder() {
    emit('showInFolder');
}

function onSave() {
    emit('save');
}
</script>

<style scoped>
.status-bar {
    --app-statusbar-padding: 0.3rem 0.75rem;
    --app-statusbar-path-max-width: 32rem;
    --app-statusbar-metrics-gap: 0.875rem;
    --app-statusbar-divider-offset: -0.5rem;
    --app-statusbar-divider-height: 0.76rem;
    --app-statusbar-folder-icon-size: 0.82rem;
    --app-status-save-label-max-width: 12rem;
}

.status-bar {
    height: var(--app-statusbar-height);
    min-height: var(--app-statusbar-height);
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-statusbar-gap);
    padding: var(--app-statusbar-padding);
    border-top: 1px solid var(--app-border);
    background: var(--app-status-bar-bg);
    color: var(--app-text-muted);
    font-size: var(--app-statusbar-font-size);
    line-height: var(--app-line-height-snug);
    transition:
        background-color var(--app-transition-standard),
        border-color var(--app-transition-standard),
        color var(--app-transition-standard);
}

.status-bar-path {
    flex: 0 1 auto;
    min-width: 0;
    max-width: var(--app-statusbar-path-max-width);
    letter-spacing: 0.01em;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.status-bar-file {
    flex: 1;
    display: flex;
    align-items: center;
    gap: var(--app-statusbar-file-gap);
    min-width: 0;
}

.status-bar-metrics {
    flex-shrink: 0;
    display: flex;
    align-items: center;
    gap: var(--app-statusbar-metrics-gap);
}

.status-bar-metrics > * + * {
    position: relative;
}

.status-bar-metrics > * + *::before {
    content: '';
    position: absolute;
    inset-inline-start: var(--app-statusbar-divider-offset);
    top: 50%;
    width: var(--app-statusbar-divider-width);
    height: var(--app-statusbar-divider-height);
    transform: translateY(-50%);
    background: var(--app-status-bar-divider);
}

.status-bar-item {
    white-space: nowrap;
}

.status-bar-zoom {
    display: inline-grid;
    justify-items: center;
    font-variant-numeric: tabular-nums;
}

.status-bar-zoom::after {
    content: attr(data-zoom-widest);
    grid-area: 1 / 1;
    visibility: hidden;
}

.status-bar-zoom-value {
    grid-area: 1 / 1;
}

.status-save-dot-button {
    min-width: var(--app-statusbar-action-size);
    max-width: var(--app-status-save-label-max-width);
    gap: var(--app-space-sm);
    color: var(--app-text-muted);
    font: inherit;
    font-weight: var(--app-font-weight-medium);
    height: var(--app-statusbar-action-size);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border: none;
    background: transparent;
    padding: 0;
    border-radius: var(--app-control-radius);
    cursor: default;
}

.status-folder-button {
    width: var(--app-statusbar-action-size);
    height: var(--app-statusbar-action-size);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border: 1px solid transparent;
    background: transparent;
    color: var(--app-text-muted);
    padding: 0;
    border-radius: var(--app-radius-xs);
    cursor: default;
    transition:
        color var(--app-transition-standard),
        background-color var(--app-transition-standard),
        border-color var(--app-transition-standard);
}

.status-folder-icon {
    width: var(--app-statusbar-folder-icon-size);
    height: var(--app-statusbar-folder-icon-size);
}

.status-folder-button.is-actionable {
    cursor: pointer;
}

.status-folder-button.is-actionable:hover {
    color: var(--app-text);
    background: var(--app-status-folder-hover-bg);
    border-color: var(--app-status-folder-hover-border);
}

.status-save-dot-button.is-actionable {
    cursor: pointer;
    color: var(--app-primary);
}

.status-save-dot-button.is-actionable:hover {
    background: var(--app-chrome-hover);
}

.status-save-dot-button.is-idle {
    opacity: var(--app-opacity-disabled);
}

.status-save-dot-button.is-failed {
    color: var(--app-error);
}

.status-save-icon {
    flex: none;
    inline-size: var(--app-icon-size-xs);
    block-size: var(--app-icon-size-xs);
}

.status-save-label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

@media (width <= 50rem) {
    .status-save-label {
        display: none;
    }
}

/* A phone shows the file name in its tab and the zoom in its toolbar; the
   row keeps what only it shows: the save state. */
@media (width <= 640px) {
    .status-bar-file,
    .status-bar-item {
        display: none;
    }

    .status-bar-metrics {
        margin-inline-start: auto;
    }
}
</style>
