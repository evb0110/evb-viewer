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
            <AppIcon name="i-ph-caret-left" />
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
            <AppIcon name="i-ph-caret-right" />
        </button>
        <button
            v-if="!snapshot.isFitWidthActive"
            type="button"
            :aria-label="`${zoomPercent}, ${t('zoom.fitWidth')}`"
            @click="emit('fit-width')"
        >
            {{ zoomPercent }} <AppIcon name="i-ph-corners-in" />
        </button>
        <AppModal
            v-model:open="jumpOpen"
            :title="t('mobile.jumpToPage')"
        >
            <template #body>
                <form
                    class="compact-page-form"
                    @submit.prevent="submit"
                >
                    <AppInput
                        ref="pageInput"
                        v-model="query"
                        autofocus
                        inputmode="numeric"
                        enterkeyhint="go"
                        size="xl"
                        :aria-label="t('mobile.jumpToPage')"
                        :aria-invalid="invalid"
                        :aria-describedby="invalid ? errorId : undefined"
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
                    <AppButton
                        type="submit"
                        :label="t('mobile.jumpToPage')"
                    />
                    <AppButton
                        type="button"
                        color="neutral"
                        variant="outline"
                        :label="t('pageDropdown.firstPage')"
                        @click="jump(1)"
                    />
                    <AppButton
                        type="button"
                        color="neutral"
                        variant="outline"
                        :label="t('pageDropdown.lastPage')"
                        @click="jump(snapshot.totalPages)"
                    />
                </form>
            </template>
        </AppModal>
    </div>
</template>

<script setup lang="ts">
import { useBackDismissal } from '@app/composables/androidBackStack';
import type { IWorkspaceToolbarSnapshot } from '@app/types/workspaceExpose';
import { findPageByPageLabelInput, type TDocumentPageLabelLookup } from '@app/modules/document-viewer/public/pageLabels';
import { getPdfPageDropdownDisplayState, stepPdfPageDropdownCommand } from '@app/modules/pdf-viewer/public/viewerState';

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

<style scoped>
.compact-page-chip {
    display: flex;
    align-items: center;
    border-radius: var(--app-radius-full);
    background: var(--app-bg-elevated);
    box-shadow: var(--app-shadow-popup);
    color: var(--app-text);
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
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.compact-page-chip button:disabled {
    color: var(--app-text-muted);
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

.compact-page-form :deep(button [data-slot='label']) {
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
