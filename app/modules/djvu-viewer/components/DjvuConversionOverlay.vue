<template>
    <AppProgressOverlay
        :open="activeOverlayPhase !== null"
        :title="overlayTitle"
        :value="percent"
        :sub-detail="stageClock"
        reserve-sub-detail
        inert-pane
        :modal="modal"
        :cancel-label="t('common.cancel')"
        @cancel="emit('cancel')"
    />
</template>

<script setup lang="ts">
import { assertNever } from '@contracts/assertNever';
import AppProgressOverlay from '@app/components/AppProgressOverlay.vue';
import { useStageElapsedClock } from '@app/composables/useStageElapsedClock';

const { t } = useTypedI18n();

// Modal only in the pane in use; a visible inactive pane shows its progress
// without taking focus or keys from the rest of the window.
const { isConverting, modal, percent, phase } = defineProps<{
    isConverting: boolean;
    modal: boolean;
    phase: 'converting' | 'assembling' | 'bookmarks' | 'optimizing' | 'opening' | null;
    percent: number;
}>();

const emit = defineEmits<{ cancel: [] }>();

// Once conversion finishes and hands off to opening the resulting PDF,
// DocumentOpeningOverlay owns the opening progress.
const activeOverlayPhase = computed(() => (isConverting && phase !== 'opening' ? (phase ?? 'preparing') : null));

// Assembling, bookmarks and the interaction pass have no page count; their
// elapsed time keeps the overlay moving on a long book.
const stageClock = useStageElapsedClock(activeOverlayPhase, new Set(['preparing', 'assembling', 'bookmarks', 'optimizing'] as const));

const overlayTitle = computed(() => {
    switch (activeOverlayPhase.value) {
        case 'converting':
            return t('djvu.overlayConverting');
        case 'assembling':
            return t('djvu.overlayAssembling');
        case 'bookmarks':
            return t('djvu.overlayBookmarks');
        case 'optimizing':
            return t('djvu.overlayOptimizing');
        case 'preparing':
        case null:
            return t('djvu.overlayPreparing');
        default:
            return assertNever(activeOverlayPhase.value);
    }
});
</script>
