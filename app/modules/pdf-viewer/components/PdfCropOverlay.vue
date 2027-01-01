<template>
    <div
        v-if="active"
        ref="overlayRef"
        class="pdf-region-selection-overlay crop-overlay is-active"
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
            class="pdf-region-selection-box crop-selection"
            :style="selectionStyle"
        />
        <div
            v-if="!selectionRect"
            class="pdf-region-selection-hint crop-hint"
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

<style scoped src="./pdfRegionSelectionOverlay.css"></style>
