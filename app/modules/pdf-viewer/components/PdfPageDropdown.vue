<template>
    <div
        ref="pageControlsRef"
        class="page-controls app-toolbar-group"
    >
        <div class="page-controls-item page-controls-item--edge">
            <ToolbarButton
                icon="ph:caret-double-left"
                :tooltip="t('pageDropdown.firstPage')"
                :disabled="disabled || commandPage <= 1"
                variant="segmented"
                @click="goToFirst"
            />
        </div>
        <div class="page-controls-item">
            <ToolbarButton
                icon="ph:caret-left"
                :tooltip="t('pageDropdown.previousPage')"
                :disabled="disabled || commandPage <= 1"
                variant="segmented"
                @click="stepPage(-1)"
            />
        </div>

        <div class="page-controls-item">
            <button
                v-if="!isEditing"
                ref="pageDisplayRef"
                class="page-controls-display"
                :class="{ 'is-loading': !hasPages }"
                :style="pageDisplay.style"
                :disabled="disabled || totalPages === 0"
                :aria-busy="!hasPages ? 'true' : undefined"
                :aria-label="pageDisplay.label"
                :title="pageDisplay.label"
                @click="startEditing"
            >
                <span
                    v-if="!hasPages"
                    class="page-controls-skeleton"
                    aria-hidden="true"
                />
                <template v-else>
                    <span class="page-controls-current">
                        <span class="page-controls-current-primary">{{ pageDisplay.parts.primary }}</span>
                        <span
                            v-if="pageDisplay.parts.secondary"
                            class="page-controls-current-secondary"
                            >{{ pageDisplay.parts.secondary }}</span
                        >
                    </span>
                    <span class="page-controls-compact">{{ commandPage }}</span>
                    <span class="page-controls-slash">/</span>
                    <span class="page-controls-total">{{ totalPages }}</span>
                </template>
            </button>
            <div
                v-else
                class="page-controls-display is-editing"
                :style="pageDisplay.style"
                @mousedown.self.prevent="pageInputRef?.focus()"
            >
                <span class="page-controls-current">
                    <input
                        ref="pageInputRef"
                        v-model="pageInputValue"
                        class="page-controls-inline-input"
                        size="1"
                        :inputmode="pageDisplay.effectivePageLabels ? 'text' : 'numeric'"
                        :aria-label="pageDisplay.label"
                        @keydown.enter.prevent="closeByKeyboard(commitPageInput)"
                        @keydown.escape.prevent="closeByKeyboard(cancelEditing)"
                        @blur="commitPageInput"
                    />
                </span>
                <span
                    v-if="hasPages"
                    class="page-controls-slash"
                    >/</span
                >
                <span
                    v-if="hasPages"
                    class="page-controls-total"
                    >{{ totalPages }}</span
                >
            </div>
        </div>

        <div class="page-controls-item">
            <ToolbarButton
                icon="ph:caret-right"
                :tooltip="t('pageDropdown.nextPage')"
                :disabled="disabled || (totalPages > 0 && commandPage >= totalPages)"
                variant="segmented"
                @click="stepPage(1)"
            />
        </div>
        <div class="page-controls-item page-controls-item--edge">
            <ToolbarButton
                icon="ph:caret-double-right"
                :tooltip="t('pageDropdown.lastPage')"
                :disabled="disabled || totalPages === 0 || commandPage >= totalPages"
                variant="segmented"
                @click="goToLast"
            />
        </div>
    </div>
</template>

<script setup lang="ts">
import { onClickOutside } from '@vueuse/core';
import type { TPdfViewMode } from '@contracts/shared';
import ToolbarButton from '@app/components/ToolbarButton.vue';
import { findPageByPageLabelInput, type TDocumentPageLabelLookup } from '@app/modules/document-viewer/public/pageLabels';
import {
    getPdfPageDropdownDisplayState,
    getPdfPageDropdownInputLabel,
    resolvePdfPageDropdownDisplayPage,
    stepPdfPageDropdownCommand,
} from '@app/modules/pdf-viewer/engine/pdfPageDropdownModel';

const { t } = useTypedI18n();

interface IProps {
    modelValue: number;
    totalPages: number;
    open: boolean;
    pageLabels?: TDocumentPageLabelLookup;
    navigationPage?: number;
    disabled?: boolean;
    viewMode?: TPdfViewMode;
}

const {
    modelValue: currentPage,
    totalPages,
    open,
    pageLabels = null,
    navigationPage = undefined,
    disabled = false,
    viewMode = 'single',
} = defineProps<IProps>();

const emit = defineEmits<{
    'update:open': [value: boolean];
    goToPage: [page: number];
}>();

const isEditing = computed({
    get: () => open,
    set: (value: boolean) => emit('update:open', value),
});
const pageInputValue = ref(currentPage.toString());
const pageInputRef = useTemplateRef<HTMLInputElement>('pageInputRef');
const pageControlsRef = useTemplateRef<HTMLElement>('pageControlsRef');
const pageDisplayRef = useTemplateRef<HTMLButtonElement>('pageDisplayRef');

const hasPages = computed(() => totalPages > 0);
const commandPage = computed(() =>
    resolvePdfPageDropdownDisplayPage({
        currentPage,
        navigationPage,
        totalPages,
    }),
);
const pageDisplay = computed(() =>
    getPdfPageDropdownDisplayState({
        page: commandPage.value,
        pageLabels,
        totalPages,
    }),
);

function syncInputValue() {
    pageInputValue.value = getPdfPageDropdownInputLabel(commandPage.value, pageDisplay.value.effectivePageLabels);
}

watch(commandPage, syncInputValue);

function startEditing() {
    if (disabled || totalPages === 0) {
        return;
    }
    isEditing.value = true;
    syncInputValue();
    void nextTick(() => {
        pageInputRef.value?.focus();
        pageInputRef.value?.select();
    });
}

function cancelEditing() {
    isEditing.value = false;
    syncInputValue();
}

// A keyboard close hands focus back to the page button the field replaced.
function closeByKeyboard(close: () => void) {
    close();
    void nextTick(() => pageDisplayRef.value?.focus());
}

function goToFirst() {
    emit('goToPage', 1);
    isEditing.value = false;
}

function stepPage(direction: -1 | 1) {
    if (direction < 0 ? commandPage.value <= 1 : totalPages > 0 && commandPage.value >= totalPages) {
        return;
    }
    const newPage = stepPdfPageDropdownCommand(commandPage.value, viewMode, totalPages, direction);
    if (newPage !== commandPage.value) {
        emit('goToPage', newPage);
    }
}

function goToLast() {
    emit('goToPage', totalPages);
    isEditing.value = false;
}

function commitPageInput() {
    if (!isEditing.value) {
        return;
    }
    const page = findPageByPageLabelInput(pageInputValue.value, totalPages, pageDisplay.value.effectivePageLabels);
    if (page !== null) {
        emit('goToPage', page);
    }
    isEditing.value = false;
}

onClickOutside(
    pageControlsRef,
    () => {
        const activeElement = document.activeElement instanceof HTMLElement ? document.activeElement : null;
        if (activeElement?.closest('.page-controls')) {
            activeElement.blur();
        }
    },
    { capture: true },
);
</script>

<style scoped>
.page-controls-display {
    display: grid;
    grid-template-columns:
        minmax(calc(var(--page-current-width-ch, 3ch) + 0.5ch), max-content)
        2ch
        minmax(var(--page-total-width-ch, 3ch), max-content);
    justify-content: center;
    align-items: center;
    padding: 0 var(--app-space-3xl);
    min-inline-size: var(--pdf-toolbar-page-field-width);
    inline-size: max-content;
    height: var(--toolbar-control-height, var(--app-toolbar-control-size));
    font-size: var(--app-text-size-body);
    font-family: var(--app-font-mono);
    background: transparent;
    border: 1px solid transparent;
    border-radius: 0;
    cursor: pointer;
    box-sizing: border-box;
    transition:
        background-color var(--app-transition-fast),
        border-color var(--app-transition-fast),
        box-shadow var(--app-transition-fast);
}

.page-controls-display:disabled {
    opacity: var(--app-toolbar-control-disabled-opacity);
}

.page-controls-display.is-loading {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    opacity: 1;
}

.page-controls-skeleton {
    width: var(--app-control-height-lg);
    max-width: 100%;
    height: var(--app-space-lg);
    border-radius: var(--app-radius-xs);
    background: color-mix(in oklab, var(--app-text-muted) 14%, var(--app-bg-muted) 86%);
}

.page-controls-display:focus {
    outline: none;
}

.page-controls-display:focus-visible,
.page-controls-display:has(.page-controls-inline-input:focus-visible) {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.page-controls-display:not(.is-editing):hover:not(:disabled) {
    background-color: var(--app-toolbar-control-hover-bg);
    border-color: var(--app-toolbar-control-hover-border);
}

.page-controls-current,
.page-controls-compact,
.page-controls-total,
.page-controls-slash,
.page-controls-inline-input {
    font-size: var(--app-text-size-body);
    font-family: var(--app-font-mono);
    font-variant-numeric: tabular-nums;
    color: var(--app-text);
    white-space: nowrap;
}

.page-controls-current {
    display: inline-flex;
    align-items: baseline;
    justify-content: flex-end;
    gap: 1ch;
    text-align: right;
    min-width: 0;
}

.page-controls-current-primary {
    color: var(--app-text);
}

.page-controls-current-secondary {
    flex-shrink: 0;
}

.page-controls-current-secondary,
.page-controls-slash {
    color: var(--app-text-dimmed);
    text-align: center;
}

.page-controls-compact {
    display: none;
    text-align: center;
}

.page-controls-total {
    color: var(--app-text-dimmed);
    text-align: left;
}

.page-controls-inline-input {
    font-family: inherit;
    background: transparent;
    border: none;
    outline: none;
    flex: 1 1 0;
    text-align: right;
    padding: 0;
    min-width: 0;
    width: 0;
}

@container (max-width: 520px) {
    .page-controls-item--edge,
    .page-controls-display:not(.is-editing) .page-controls-current,
    .page-controls-slash,
    .page-controls-total {
        display: none;
    }

    .page-controls-item:nth-child(2) {
        --toolbar-segmented-radius-start: var(--app-toolbar-segmented-inner-radius);
    }

    .page-controls-item:nth-last-child(2) {
        --toolbar-segmented-radius-end: var(--app-toolbar-segmented-inner-radius);
    }

    .page-controls-display {
        grid-template-columns: minmax(calc(var(--page-total-width-ch, 3ch) + 0.5ch), 1fr);
    }

    .page-controls-compact {
        display: block;
    }

    .page-controls-inline-input {
        text-align: center;
    }
}
</style>
