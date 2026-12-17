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
/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .crop-hint {
        display: none;
    }
}
</style>
