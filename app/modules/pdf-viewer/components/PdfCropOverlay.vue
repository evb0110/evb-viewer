<template>
    <div
        v-if="active"
        ref="overlayRef"
        class="crop-overlay is-active"
        role="dialog"
        aria-modal="true"
        :aria-label="hintLabel"
        tabindex="0"
        @pointerdown="handlePointerDown"
        @pointermove="handlePointerMove"
        @pointerup="handlePointerUp"
        @pointercancel="cancelSelection"
        @contextmenu="handleContextMenu"
        @wheel="handleWheel"
        @keydown="handleKeyboardKey"
    >
        <div
            v-if="selectionRect"
            class="crop-selection"
            :style="selectionStyle"
        />
        <div
            v-if="!selectionRect"
            class="crop-hint"
            @pointerdown.stop
            @pointerup.stop
        >
            <span>{{ hintLabel }}</span>
            <AppButton
                type="button"
                variant="outline"
                color="neutral"
                size="xs"
                @click.stop="cancelSelection"
                >{{ t('common.cancel') }}</AppButton
            >
        </div>
    </div>
</template>

<script setup lang="ts">
import {
    usePdfRegionSelectionOverlay,
    type IRegionSelectionOverlayBaseProps,
    type IRegionSelectionOverlayEmits,
} from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfRegionSelectionOverlay';
import { pdfCropSelectionKeyboardKey } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfCropSelection';
import { usePdfSelectionOverlayFocus } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfSelectionOverlayFocus';
import { regionRectStyle } from '@app/modules/pdf-viewer/engine/regionRectStyle';

const { active, selectionRect, hintLabel } = defineProps<IRegionSelectionOverlayBaseProps>();
const emit = defineEmits<IRegionSelectionOverlayEmits>();
const overlayRef = shallowRef<HTMLElement | null>(null);
const { t } = useTypedI18n();
const keyboardController = inject(pdfCropSelectionKeyboardKey, null);

const { handlePointerDown, handlePointerMove, handlePointerUp, handleContextMenu, handleWheel } = usePdfRegionSelectionOverlay(
    () => active,
    emit,
);

const selectionStyle = computed(() => regionRectStyle(selectionRect));

function cancelSelection() {
    emit('cancel');
}

const { handleKeyboardKey } = usePdfSelectionOverlayFocus({
    isActive: () => active,
    overlayRef,
    keyboardController,
    onCancel: cancelSelection,
});
</script>

<style scoped>
.crop-overlay {
    --app-crop-cutout-fill: color-mix(in oklab, var(--app-bg) 55%, transparent);
    --app-crop-selection-border: color-mix(in oklab, var(--app-primary) 85%, var(--app-bg) 15%);
    --app-crop-selection-border-width: 2px;
    --app-crop-selection-radius: 1px;
    --app-crop-hint-bg: color-mix(in oklab, var(--app-bg) 88%, var(--app-border) 12%);
    --app-crop-hint-fg: var(--app-text-muted);
    --app-crop-hint-border: var(--app-border);
    --app-crop-hint-padding: 0.33rem 0.55rem;
    --app-crop-hint-radius: 999px;
    --app-crop-hint-font-size: 0.7rem;
    --app-crop-hint-offset-top: 0.65rem;
}

html.dark .crop-overlay {
    --app-crop-cutout-fill: color-mix(in oklab, var(--app-bg) 48%, transparent);
    --app-crop-selection-border: color-mix(in oklab, var(--app-primary) 90%, var(--app-bg) 10%);
    --app-crop-hint-bg: color-mix(in oklab, var(--app-bg-elevated) 86%, var(--app-border) 14%);
    --app-crop-hint-fg: var(--app-text);
    --app-crop-hint-border: color-mix(in oklab, var(--app-border) 80%, var(--app-text-muted) 20%);
}

.crop-overlay {
    position: absolute;
    inset: 0;
    z-index: var(--app-z-pdf-selection-overlay);
    overflow: hidden;
    pointer-events: none;
    user-select: none;
    outline: none;
}

.crop-overlay.is-active {
    pointer-events: auto;
    cursor: crosshair;
    touch-action: none;
}

.crop-selection {
    position: absolute;
    box-sizing: border-box;
    border-radius: var(--app-crop-selection-radius);
    border: var(--app-crop-selection-border-width) solid var(--app-crop-selection-border);
    box-shadow: 0 0 0 9999px var(--app-crop-cutout-fill);
}

.crop-hint {
    position: absolute;
    top: var(--app-crop-hint-offset-top);
    left: 50%;
    transform: translateX(-50%);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-wrap: wrap;
    gap: var(--app-space-3xl);
    max-width: calc(100% - var(--app-space-12xl));
    padding: var(--app-crop-hint-padding);
    border-radius: var(--app-crop-hint-radius);
    border: 1px solid var(--app-crop-hint-border);
    background: var(--app-crop-hint-bg);
    color: var(--app-crop-hint-fg);
    font-size: var(--app-crop-hint-font-size);
    line-height: 1.25;
    text-align: center;
    pointer-events: auto;
    animation: crop-hint-enter 180ms ease-out;
}

@media (prefers-reduced-motion: reduce) {
    .crop-hint {
        animation: none;
    }
}

@keyframes crop-hint-enter {
    from {
        opacity: 0;
        transform: translateX(-50%) translateY(-4px);
    }

    to {
        opacity: 1;
        transform: translateX(-50%) translateY(0);
    }
}

/* On a phone the mode bar below the page carries the hint and Cancel. */
html[data-shell-layout='compact'] .crop-hint {
    display: none;
}
</style>
