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
                    :class="[saveDotClass, { 'is-actionable': canSave }]"
                    :disabled="!canSave"
                    :aria-label="saveDotAriaLabel"
                    @click="onSave"
                >
                    <span class="status-save-dot" />
                </button>
            </AppTooltip>
        </div>
    </footer>
</template>

<script setup lang="ts">
import { ZOOM } from '@app/constants/pdfLayout';

defineProps<{
    filePath: string;
    fileSizeLabel: string;
    zoomLabel: string;
    canShowInFolder: boolean;
    showInFolderTooltip: string;
    showInFolderAriaLabel: string;
    saveDotClass: string;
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
    --app-statusbar-save-dot-size: 0.56rem;
    --app-statusbar-pulse-opacity: 0.72;
    --app-status-save-dot-idle-bg: color-mix(in oklab, var(--app-text-dimmed) 72%, var(--app-bg) 28%);
    --app-status-save-dot-idle-ring: color-mix(in oklab, var(--app-bg) 36%, var(--app-border) 64%);
    --app-status-save-dot-dirty-bg: oklch(76% 0.16 74deg);
    --app-status-save-dot-dirty-ring: oklch(52% 0.09 64deg);
    --app-status-save-dot-clean-bg: oklch(64% 0.16 147deg);
    --app-status-save-dot-clean-ring: oklch(44% 0.11 147deg);
    --app-status-save-dot-saving-bg: oklch(61% 0.18 259deg);
    --app-status-save-dot-saving-ring: oklch(43% 0.1 259deg);
    --app-status-save-dot-failed-bg: oklch(58% 0.2 27deg);
    --app-status-save-dot-failed-ring: oklch(41% 0.13 27deg);
}

html.dark .status-bar {
    --app-status-save-dot-idle-bg: color-mix(in oklab, var(--app-text-dimmed) 80%, var(--app-bg) 20%);
    --app-status-save-dot-idle-ring: color-mix(in oklab, var(--app-border) 72%, transparent 28%);
    --app-status-save-dot-dirty-bg: oklch(78% 0.15 74deg);
    --app-status-save-dot-dirty-ring: oklch(60% 0.1 66deg);
    --app-status-save-dot-clean-bg: oklch(69% 0.15 147deg);
    --app-status-save-dot-clean-ring: oklch(53% 0.1 147deg);
    --app-status-save-dot-saving-bg: oklch(68% 0.16 259deg);
    --app-status-save-dot-saving-ring: oklch(51% 0.1 259deg);
    --app-status-save-dot-failed-bg: oklch(65% 0.19 27deg);
    --app-status-save-dot-failed-ring: oklch(48% 0.12 27deg);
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
    color: var(--app-text-dimmed);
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
    left: var(--app-statusbar-divider-offset);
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
    width: var(--app-statusbar-action-size);
    height: var(--app-statusbar-action-size);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border: none;
    background: transparent;
    padding: 0;
    border-radius: var(--app-radius-full);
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
    color: var(--app-text-dimmed);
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
}

.status-save-dot {
    width: var(--app-statusbar-save-dot-size);
    height: var(--app-statusbar-save-dot-size);
    border-radius: var(--app-radius-full);
    background: var(--app-status-save-dot-idle-bg);
    box-shadow: 0 0 0 1px var(--app-status-save-dot-idle-ring);
    transition:
        transform var(--app-transition-standard),
        background-color var(--app-transition-standard),
        box-shadow var(--app-transition-standard);
}

.status-save-dot-button.is-dirty .status-save-dot {
    background: var(--app-status-save-dot-dirty-bg);
    box-shadow: 0 0 0 1px var(--app-status-save-dot-dirty-ring);
}

.status-save-dot-button.is-clean .status-save-dot {
    background: var(--app-status-save-dot-clean-bg);
    box-shadow: 0 0 0 1px var(--app-status-save-dot-clean-ring);
}

.status-save-dot-button.is-failed .status-save-dot {
    background: var(--app-status-save-dot-failed-bg);
    box-shadow: 0 0 0 1px var(--app-status-save-dot-failed-ring);
}

.status-save-dot-button.is-saving .status-save-dot {
    background: var(--app-status-save-dot-saving-bg);
    box-shadow: 0 0 0 1px var(--app-status-save-dot-saving-ring);
    animation: status-save-dot-pulse 1s ease-in-out infinite;
}

.status-save-dot-button.is-actionable:hover .status-save-dot {
    transform: scale(1.15);
}

html.app-low-graphics .status-save-dot-button.is-saving .status-save-dot {
    animation: none;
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

@media (prefers-reduced-motion: reduce) {
    .status-save-dot-button.is-saving .status-save-dot {
        animation: none;
    }
}

@keyframes status-save-dot-pulse {
    0%,
    100% {
        transform: scale(1);
        opacity: 1;
    }

    50% {
        transform: scale(1.15);
        opacity: var(--app-statusbar-pulse-opacity);
    }
}
</style>
