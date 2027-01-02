<template>
    <div class="zoom-controls app-toolbar-group">
        <div class="zoom-controls-item zoom-controls-item--step">
            <ToolbarButton
                icon="ph:minus"
                :tooltip="t('zoom.zoomOut')"
                :shortcut="shortcutLabels.zoomOut"
                :disabled="disabled || normalizedEffectiveZoom <= ZOOM.MIN"
                variant="segmented"
                @click="stepZoom(-1)"
            />
        </div>

        <div class="zoom-controls-item zoom-controls-item--display">
            <button
                v-if="disabled || !hasZoom"
                class="zoom-controls-display"
                :class="{ 'is-loading': !hasZoom }"
                :aria-busy="!hasZoom ? 'true' : undefined"
                disabled
            >
                <span
                    v-if="!hasZoom"
                    class="zoom-controls-skeleton"
                    aria-hidden="true"
                />
                <span
                    v-else
                    class="zoom-controls-display-value"
                    >{{ zoomDisplay }}</span
                >
            </button>

            <AppPopover
                v-else
                v-model:open="isOpen"
                :content="{ collisionPadding: 8 }"
            >
                <button class="zoom-controls-display">
                    <span class="zoom-controls-display-value">{{ zoomDisplay }}</span>
                </button>

                <template #content>
                    <div class="zoom-dropdown app-floating-scroll-region app-scrollbar app-scroll-region--balanced">
                        <div class="zoom-chip-grid">
                            <button
                                v-for="preset in zoomPresets"
                                :key="preset.value"
                                :class="['zoom-chip', { 'is-active': isPresetActive(preset.value) }]"
                                :aria-pressed="isPresetActive(preset.value)"
                                @click="handleSetZoom(preset.value)"
                            >
                                {{ preset.label }}
                            </button>
                            <div class="zoom-chip zoom-chip-custom">
                                <input
                                    ref="customInputRef"
                                    v-model="customZoomValue"
                                    class="zoom-chip-custom-input"
                                    type="text"
                                    inputmode="decimal"
                                    :aria-label="t('zoom.custom')"
                                    @input="customZoomDirty = true"
                                    @keydown.enter="applyCustomZoom"
                                    @focus="selectCustomZoomInput"
                                />
                                <span class="zoom-chip-custom-suffix">%</span>
                            </div>
                        </div>

                        <div class="zoom-divider" />

                        <div class="zoom-toggle-group zoom-toggle-group--fit">
                            <button
                                :class="['zoom-toggle-btn', { 'is-active': isFitModeActive('width') }]"
                                :aria-pressed="isFitModeActive('width')"
                                @click="handleSetFitMode('width')"
                            >
                                <AppIcon
                                    name="i-ph-arrows-out-line-horizontal"
                                    class="zoom-toggle-icon"
                                />
                                <span class="zoom-toggle-label">{{ t('zoom.fitWidth') }}</span>
                            </button>
                            <button
                                :class="['zoom-toggle-btn', { 'is-active': isFitModeActive('height') }]"
                                :aria-pressed="isFitModeActive('height')"
                                @click="handleSetFitMode('height')"
                            >
                                <AppIcon
                                    name="i-ph-arrows-out-line-vertical"
                                    class="zoom-toggle-icon"
                                />
                                <span class="zoom-toggle-label">{{ t('zoom.fitHeight') }}</span>
                            </button>
                        </div>

                        <div class="zoom-toggle-group zoom-toggle-group--area">
                            <button
                                type="button"
                                class="zoom-toggle-btn"
                                data-zoom-to-area
                                :title="t('zoom.zoomToAreaTip', { modifier: areaZoomModifierLabel })"
                                @click="handleZoomToArea"
                            >
                                <AppIcon
                                    name="i-ph-selection-plus"
                                    class="zoom-toggle-icon"
                                />
                                <span class="zoom-toggle-label">{{ t('zoom.zoomToArea') }}</span>
                            </button>
                        </div>

                        <div
                            v-if="canEqualizePageWidths"
                            class="zoom-toggle-group zoom-toggle-group--equalize"
                        >
                            <button
                                type="button"
                                :class="['zoom-toggle-btn', { 'is-active': equalizePageWidths }]"
                                :aria-pressed="equalizePageWidths"
                                @click="handleToggleEqualizePageWidths"
                            >
                                <AppIcon
                                    name="i-ph-arrows-out-line-horizontal"
                                    class="zoom-toggle-icon"
                                />
                                <span class="zoom-toggle-label">{{ t('zoom.equalizePageWidths') }}</span>
                            </button>
                        </div>

                        <div
                            v-if="canUseViewModes"
                            class="zoom-divider"
                        />

                        <div
                            v-if="canUseViewModes"
                            class="zoom-toggle-group zoom-toggle-group--view-modes"
                        >
                            <button
                                :class="['zoom-toggle-btn', { 'is-active': isViewModeActive('single') }]"
                                :aria-pressed="isViewModeActive('single')"
                                :aria-label="t('zoom.singlePage')"
                                @click="handleSetViewMode('single')"
                            >
                                <AppIcon
                                    name="i-ph-file"
                                    class="zoom-toggle-icon"
                                />
                                <span class="zoom-toggle-label">{{ t('zoom.singleShort') }}</span>
                            </button>
                            <button
                                :class="['zoom-toggle-btn', { 'is-active': isViewModeActive('facing') }]"
                                :aria-pressed="isViewModeActive('facing')"
                                :aria-label="t('zoom.facingPages')"
                                @click="handleSetViewMode('facing')"
                            >
                                <AppIcon
                                    name="i-ph-book-open"
                                    class="zoom-toggle-icon"
                                />
                                <span class="zoom-toggle-label">{{ t('zoom.facingShort') }}</span>
                            </button>
                            <button
                                :class="['zoom-toggle-btn', { 'is-active': isViewModeActive('facing-first-single') }]"
                                :aria-pressed="isViewModeActive('facing-first-single')"
                                :aria-label="t('zoom.facingWithFirstSingle')"
                                @click="handleSetViewMode('facing-first-single')"
                            >
                                <span class="zoom-toggle-icon-badge">
                                    <AppIcon
                                        name="i-ph-book-open"
                                        class="zoom-toggle-icon"
                                    />
                                    <span class="zoom-badge">1</span>
                                </span>
                                <span class="zoom-toggle-label">{{ t('zoom.facingFirstShort') }}</span>
                            </button>
                        </div>
                    </div>
                </template>
            </AppPopover>
        </div>

        <div class="zoom-controls-item zoom-controls-item--step">
            <ToolbarButton
                icon="ph:plus"
                :tooltip="t('zoom.zoomIn')"
                :shortcut="shortcutLabels.zoomIn"
                :disabled="disabled || normalizedEffectiveZoom >= ZOOM.MAX"
                variant="segmented"
                @click="stepZoom(1)"
            />
        </div>
    </div>
</template>

<script setup lang="ts">
import { stepDocumentZoom } from '@app/modules/document-viewer/public/zoom';
import type { TFitMode, TZoomMode, TPdfViewMode } from '@contracts/shared';
import { ZOOM } from '@app/constants/pdfLayout';
import { clampPdfManualZoom } from '@app/modules/pdf-viewer/runtime/zoom/resolvePdfZoomScale';
import { useShortcutLabels } from '@app/constants/shortcuts';
import { isMacClientPlatform } from '@app/utils/clientPlatform';
import ToolbarButton from '@app/components/ToolbarButton.vue';

const { t } = useTypedI18n();

interface IProps {
    zoom: number;
    effectiveZoom: number;
    zoomMode: TZoomMode;
    fitMode: TFitMode;
    viewMode: TPdfViewMode;
    open: boolean;
    disabled?: boolean;
    /** False while there is no page to measure: the field stays empty. */
    hasZoom?: boolean;
    canUseViewModes?: boolean;
    equalizePageWidths?: boolean;
    canEqualizePageWidths?: boolean;
}

const {
    zoom,
    effectiveZoom,
    zoomMode,
    viewMode,
    open,
    canUseViewModes = true,
    equalizePageWidths = false,
    canEqualizePageWidths = false,
    disabled = false,
    hasZoom = true,
} = defineProps<IProps>();

const emit = defineEmits<{
    'update:zoom': [level: number];
    'update:zoomMode': [mode: TZoomMode];
    'update:fitMode': [mode: TFitMode];
    'update:viewMode': [mode: TPdfViewMode];
    'update:equalizePageWidths': [value: boolean];
    'update:open': [value: boolean];
    'fit-width': [];
    'fit-height': [];
    'zoom-to-area': [];
}>();

const isOpen = computed({
    get: () => open,
    set: (value: boolean) => emit('update:open', value),
});
const customZoomValue = ref(formatZoomValue(zoom));
const customZoomDirty = ref(false);
const customInputRef = useTemplateRef<HTMLInputElement>('customInputRef');

const shortcutLabels = useShortcutLabels();
const areaZoomModifierLabel = computed(() => (isMacClientPlatform() ? '\u2318' : 'Ctrl'));

function normalizeZoomLevel(value: number) {
    return clampPdfManualZoom(value);
}

function normalizeDisplayZoomLevel(value: number) {
    if (!Number.isFinite(value) || value <= 0) {
        return 1;
    }
    return normalizeZoomLevel(value);
}

const normalizedZoom = computed(() => normalizeZoomLevel(zoom));
const normalizedEffectiveZoom = computed(() => {
    if (typeof effectiveZoom === 'number' && Number.isFinite(effectiveZoom)) {
        return normalizeDisplayZoomLevel(effectiveZoom);
    }
    return normalizedZoom.value;
});

function close() {
    isOpen.value = false;
}

watch(
    [isOpen, normalizedEffectiveZoom],
    ([openNow, effectiveZoomValue], previous) => {
        const opened = openNow && previous?.[0] === false;
        const zoomChanged = !previous || effectiveZoomValue !== previous[1];
        if (opened || zoomChanged) {
            customZoomValue.value = formatZoomValue(effectiveZoomValue);
            customZoomDirty.value = false;
        }
        if (opened && !isCoarsePointer()) {
            void nextTick(() => {
                customInputRef.value?.focus();
                customInputRef.value?.select();
            });
        }
    },
    { immediate: true },
);

function isCoarsePointer() {
    return typeof window !== 'undefined' && typeof window.matchMedia === 'function' && window.matchMedia('(pointer: coarse)').matches;
}

function formatZoomValue(value: number) {
    return Math.round(value * 100).toString();
}

// A busy document keeps showing its zoom while the control is disabled.
const zoomDisplay = computed(() => `${formatZoomValue(normalizedEffectiveZoom.value)}%`);

const zoomPresets = ZOOM.PRESETS;

function stepZoom(direction: -1 | 1) {
    setCustomZoomFromDisplay(stepDocumentZoom(normalizedEffectiveZoom.value, direction));
}

function isPresetActive(presetValue: number) {
    return Math.abs(normalizedEffectiveZoom.value - presetValue) < 0.01;
}

function isFitModeActive(mode: TFitMode) {
    const expectedZoomMode: TZoomMode = mode === 'height' ? 'fit-height' : 'fit-width';
    return zoomMode === expectedZoomMode;
}

function setCustomZoomFromDisplay(displayZoom: number) {
    const nextDisplayZoom = normalizeZoomLevel(displayZoom);
    emit('update:zoom', nextDisplayZoom);
    emit('update:zoomMode', 'custom');
}

function handleSetZoom(level: number) {
    setCustomZoomFromDisplay(normalizeZoomLevel(level));
    close();
}

function handleSetFitMode(mode: TFitMode) {
    emit('update:fitMode', mode);
    if (mode === 'height') {
        emit('fit-height');
    } else {
        emit('fit-width');
    }
    close();
}

function handleZoomToArea() {
    close();
    emit('zoom-to-area');
}

function isViewModeActive(mode: TPdfViewMode) {
    return viewMode === mode;
}

function handleSetViewMode(mode: TPdfViewMode) {
    emit('update:viewMode', mode);
    close();
}

function handleToggleEqualizePageWidths() {
    emit('update:equalizePageWidths', !equalizePageWidths);
    close();
}

function applyCustomZoom(event?: KeyboardEvent) {
    if (event?.isComposing) {
        return;
    }
    event?.preventDefault();
    if (!customZoomDirty.value) {
        close();
        return;
    }
    const parsed = Number.parseFloat(customZoomValue.value);
    if (!Number.isFinite(parsed)) {
        customZoomValue.value = formatZoomValue(normalizedEffectiveZoom.value);
        void nextTick(() => {
            customInputRef.value?.select();
        });
        return;
    }

    const displayZoom = normalizeZoomLevel(parsed / 100);
    setCustomZoomFromDisplay(displayZoom);
    customZoomValue.value = formatZoomValue(displayZoom);
    close();
}

function selectCustomZoomInput(event: FocusEvent) {
    if (event.target instanceof HTMLInputElement) {
        event.target.select();
    }
}
</script>

<style scoped>
.zoom-controls {
    --zoom-control-side-width: var(--toolbar-control-height, var(--app-toolbar-control-size));
    --toolbar-segmented-button-width: var(--zoom-control-side-width);
    --zoom-control-display-width: var(--pdf-toolbar-zoom-display-width, 6.5rem);
}

.zoom-controls-item--step {
    display: var(--pdf-toolbar-zoom-step-display, flex);
}

.zoom-controls-item--display {
    flex: 0 0 var(--zoom-control-display-width);
}

.zoom-controls-display {
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 0;
    width: 100%;
    min-width: 100%;
    max-width: 100%;
    height: var(--toolbar-control-height, var(--app-toolbar-control-size));
    background: transparent;
    border: 1px solid transparent;
    border-radius: var(--pdf-toolbar-zoom-display-radius, 0);
    cursor: pointer;
    color: var(--app-text);
    transition:
        background-color var(--app-transition-fast),
        border-color var(--app-transition-fast),
        box-shadow var(--app-transition-fast);
}

.zoom-controls-display:disabled {
    opacity: var(--app-toolbar-control-disabled-opacity);
}

.zoom-controls-display:focus {
    outline: none;
}

.zoom-controls-display:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);
}

.zoom-controls-display:hover:not(:disabled) {
    background-color: var(--app-toolbar-control-hover-bg);
    border-color: var(--app-toolbar-control-hover-border);
}

.zoom-controls-display-value {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 0;
    font-size: var(--app-text-size-body);
    line-height: 1;
    font-family: var(--app-font-mono);
    font-variant-numeric: tabular-nums;
    color: var(--app-text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.zoom-dropdown {
    padding: var(--app-space-lg);
    width: max-content;
    min-width: min(var(--app-pdf-zoom-menu-width), var(--app-overlay-viewport-width));
    max-width: var(--app-overlay-viewport-width);
    background: var(--app-toolbar-group-bg);
}

.zoom-divider {
    height: var(--app-zoom-menu-separator-height);
    background-color: var(--app-toolbar-separator);
    margin: var(--app-space-lg) 0;
}

.zoom-chip-grid {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: var(--app-space-3xs);
}

.zoom-chip,
.zoom-toggle-btn {
    display: flex;
    align-items: center;
    justify-content: center;
    min-height: var(--app-zoom-control-min-height);
    padding: 0 var(--app-space-lg);
    border: 1px solid transparent;
    border-radius: var(--app-radius-md);
    background: transparent;
    color: var(--app-toolbar-control-inactive-fg);
    font-size: var(--app-text-size-body-sm);
    font-variant-numeric: tabular-nums;
    cursor: pointer;
    transition:
        background-color var(--app-transition-fast),
        border-color var(--app-transition-fast),
        color var(--app-transition-fast);
}

.zoom-chip:hover,
.zoom-toggle-btn:hover {
    background-color: var(--app-toolbar-control-hover-bg);
    border-color: var(--app-toolbar-control-hover-border);
    color: var(--app-toolbar-control-hover-fg);
}

.zoom-chip.is-active,
.zoom-toggle-btn.is-active {
    background-color: var(--app-control-active-bg);
    border-color: var(--app-control-active-border);
    color: var(--app-text);
}

.zoom-chip.is-active:hover,
.zoom-toggle-btn.is-active:hover {
    background-color: var(--app-control-active-hover-bg);
    border-color: var(--app-control-active-hover-border);
}

.zoom-chip:focus-visible,
.zoom-toggle-btn:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);
}

.zoom-chip-custom {
    position: relative;
    cursor: text;
    background-color: var(--app-toolbar-control-active-bg);
    border-color: var(--app-toolbar-control-active-border);
    color: var(--app-toolbar-control-hover-fg);
    padding: 0;
}

.zoom-chip-custom:hover {
    background-color: var(--app-toolbar-control-active-bg);
    border-color: var(--app-toolbar-control-active-border);
}

.zoom-chip-custom:focus-within {
    border-color: var(--app-toolbar-focus-ring);
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);
}

.zoom-chip-custom-input {
    width: 0;
    min-width: 100%;
    height: 100%;
    background: transparent;
    border: none;
    text-align: center;
    font-size: var(--app-text-size-body-sm);
    font-variant-numeric: tabular-nums;
    color: var(--app-text);
    padding: 0 calc(var(--app-space-9xl) + var(--app-space-3xs)) 0 0;
    outline: none;
}

.zoom-chip-custom-suffix {
    position: absolute;
    right: var(--app-space-lg);
    top: 50%;
    transform: translateY(-50%);
    font-size: var(--app-text-size-micro);
    color: var(--app-text-dimmed);
    pointer-events: none;
}

.zoom-toggle-group {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(7rem, 100%), 1fr));
    gap: var(--app-space-3xs);
}

.zoom-toggle-group--fit {
    display: flex;
    flex-wrap: wrap;
}

.zoom-toggle-group--fit .zoom-toggle-btn {
    flex: 1 1 auto;
}

.zoom-toggle-group--fit .zoom-toggle-label {
    white-space: nowrap;
}

.zoom-toggle-group--area {
    grid-template-columns: minmax(0, 1fr);
    margin-top: var(--app-space-3xs);
}

.zoom-toggle-group--equalize {
    grid-template-columns: minmax(0, 1fr);
    margin-top: var(--app-space-3xs);
}

.zoom-toggle-group--view-modes {
    grid-template-columns: repeat(3, minmax(0, 1fr));
}

.zoom-toggle-btn {
    gap: var(--app-space-lg);
    min-width: 0;
    padding: var(--app-space-sm) var(--app-space-3xl);
}

.zoom-toggle-icon {
    width: var(--app-zoom-icon-size);
    height: var(--app-zoom-icon-size);
    flex-shrink: 0;
}

.zoom-toggle-label {
    min-width: 0;
    overflow-wrap: anywhere;
    line-height: 1.15;
}

.zoom-toggle-icon-badge {
    position: relative;
    display: inline-flex;
    flex-shrink: 0;
    width: var(--app-zoom-icon-size);
    height: var(--app-zoom-icon-size);
}

.zoom-badge {
    position: absolute;
    top: calc(-1 * var(--app-space-3xs));
    right: calc(var(--app-space-6xl) / -2);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: var(--app-space-9xl);
    height: var(--app-space-9xl);
    padding: 0 var(--app-space-3xs);
    border-radius: var(--app-radius-full);
    border: 1px solid var(--app-border);
    background: var(--app-bg);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-tiny);
    line-height: 1;
    font-weight: var(--app-font-weight-bold);
}

.zoom-toggle-btn.is-active .zoom-badge {
    color: var(--app-text);
}

.zoom-controls-display.is-loading {
    opacity: 1;
}

.zoom-controls-skeleton {
    width: var(--app-control-height-md);
    max-width: 100%;
    height: var(--app-space-lg);
    border-radius: var(--app-radius-xs);
    background: color-mix(in oklab, var(--app-text-muted) 14%, var(--app-bg-muted) 86%);
}
</style>
