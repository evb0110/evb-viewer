<template>
    <div
        class="compact-page-chip"
        :inert="immersiveHidden"
        :class="{ 'is-immersive-hidden': immersiveHidden }"
    >
        <button
            v-if="!snapshot.continuousScroll"
            type="button"
            :aria-label="t('pageDropdown.previousPage')"
            :disabled="snapshot.currentPage <= 1"
            @click="step(-1)"
        >
            <UIcon name="i-ph-caret-left" />
        </button>
        <button
            type="button"
            :aria-label="`${display.label}, ${t('mobile.jumpToPage')}`"
            aria-haspopup="dialog"
            @click="openJump"
        >
            {{ display.label }}
        </button>
        <button
            v-if="!snapshot.continuousScroll"
            type="button"
            :aria-label="t('pageDropdown.nextPage')"
            :disabled="snapshot.currentPage >= snapshot.totalPages"
            @click="step(1)"
        >
            <UIcon name="i-ph-caret-right" />
        </button>
        <button
            v-if="!snapshot.isFitWidthActive"
            type="button"
            :aria-label="`${zoomPercent}, ${t('zoom.fitWidth')}`"
            @click="emit('fit-width')"
        >
            {{ zoomPercent }} <UIcon name="i-ph-corners-in" />
        </button>
        <UModal
            v-model:open="jumpOpen"
            :title="t('mobile.jumpToPage')"
        >
            <template #body>
                <form
                    class="compact-page-form"
                    @submit.prevent="submit"
                >
                    <UInput
                        ref="pageInput"
                        v-model="query"
                        autofocus
                        :inputmode="hasCustomLabels ? 'text' : 'numeric'"
                        enterkeyhint="go"
                        size="xl"
                        :aria-label="t('mobile.jumpToPage')"
                        :aria-invalid="invalid"
                        :aria-describedby="invalid ? errorId : undefined"
                        :ui="{ base: 'text-base' }"
                        @update:model-value="invalid = false"
                    />
                    <p
                        v-if="invalid"
                        :id="errorId"
                        class="compact-page-error"
                        role="alert"
                    >
                        {{ t('mobile.invalidPage', { total: snapshot.totalPages }) }}
                    </p>
                    <UButton
                        type="submit"
                        :label="t('mobile.jumpToPage')"
                    />
                    <UButton
                        type="button"
                        color="neutral"
                        variant="ghost"
                        :label="t('pageDropdown.firstPage')"
                        @click="jump(1)"
                    />
                    <UButton
                        type="button"
                        color="neutral"
                        variant="ghost"
                        :label="t('pageDropdown.lastPage')"
                        @click="jump(snapshot.totalPages)"
                    />
                </form>
            </template>
        </UModal>
    </div>
</template>

<script setup lang="ts">
import { useBackDismissal } from '@app/modules/workspace-shell/composables/androidBackStack';
import type { IWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import { findPageByPageLabelInput, isImplicitDefaultPageLabels, type TDocumentPageLabelLookup } from '@app/modules/document-viewer/public';
import { getPdfPageDropdownDisplayState, stepPdfPageDropdownCommand } from '@app/modules/pdf-viewer/public';

const {
    snapshot,
    pageLabels,
    immersiveHidden = false,
} = defineProps<{
    snapshot: IWorkspaceToolbarSnapshot;
    pageLabels: TDocumentPageLabelLookup;
    immersiveHidden?: boolean;
}>();
const emit = defineEmits<{ jump: [page: number]; 'fit-width': []; 'update:jump-open': [open: boolean] }>();
const { t } = useTypedI18n();
const jumpOpen = ref(false);
useBackDismissal(jumpOpen, () => {
    jumpOpen.value = false;
});
const query = ref('');
const invalid = ref(false);
const errorId = useId();
const pageInput = useTemplateRef<{ inputRef: HTMLInputElement | null }>('pageInput');
const zoomPercent = computed(() => `${Math.round(snapshot.effectiveZoom * 100)}%`);
const display = computed(() =>
    getPdfPageDropdownDisplayState({
        page: snapshot.currentPage,
        totalPages: snapshot.totalPages,
        pageLabels,
    }),
);
const hasCustomLabels = computed(() => {
    const labels = display.value.effectivePageLabels;
    if (!labels) {
        return false;
    }
    return 'ranges' in labels
        ? labels.ranges.length > 0 && !isImplicitDefaultPageLabels(labels.ranges, labels.totalPages)
        : labels.some((label, index) => label !== String(index + 1));
});
watch(jumpOpen, (open) => emit('update:jump-open', open));
onScopeDispose(() => {
    if (jumpOpen.value) {
        emit('update:jump-open', false);
    }
});
function openJump() {
    query.value = display.value.parts.primary;
    invalid.value = false;
    jumpOpen.value = true;
}
function jump(page: number) {
    emit('jump', page);
    jumpOpen.value = false;
}
function submit() {
    const page = findPageByPageLabelInput(query.value, snapshot.totalPages, display.value.effectivePageLabels);
    if (page === null) {
        invalid.value = true;
        pageInput.value?.inputRef?.focus();
        return;
    }
    jump(page);
}
function step(direction: -1 | 1) {
    jump(stepPdfPageDropdownCommand(snapshot.currentPage, snapshot.viewMode, snapshot.totalPages, direction));
}
</script>

<style lang="scss" scoped>
.compact-page-chip {
    display: flex;
    align-items: center;
    border-radius: var(--app-radius-full);
    background: var(--ui-bg-elevated);
    box-shadow: var(--shadow-popup);
    color: var(--ui-text);
    font-variant-numeric: tabular-nums;
    transition:
        transform 160ms ease,
        opacity 160ms ease;
}

.compact-page-chip.is-immersive-hidden {
    transform: translateY(100%);
    opacity: 0;
    pointer-events: none;
}

.compact-page-chip button {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: var(--app-compact-modebar-gap);
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
    padding-inline: var(--app-compact-page-chip-padding-inline);
    border-radius: var(--app-radius-full);
}

.compact-page-chip button:focus-visible {
    @include app.focus-ring-inset;
}

.compact-page-chip button:disabled {
    color: var(--ui-text-muted);
}

.compact-page-form {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--app-space-3xl);
}

.compact-page-form > :first-child,
.compact-page-form > .compact-page-error,
.compact-page-form > [type='submit'] {
    grid-column: 1 / -1;
}

.compact-page-form :deep(input),
.compact-page-form :deep(button) {
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
}

.compact-page-form :deep(button) {
    justify-content: center;
}

.compact-page-form :deep(button .truncate) {
    white-space: normal;
    overflow: visible;
    overflow-wrap: break-word;
    line-height: var(--app-line-height-text);
}

@media (prefers-reduced-motion: reduce) {
    .compact-page-chip {
        transition: none;
    }
}
</style>
