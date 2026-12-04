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
                grouped
                variant="segmented"
                @click="goToFirst"
            />
        </div>
        <div class="page-controls-item">
            <ToolbarButton
                icon="ph:caret-left"
                :tooltip="t('pageDropdown.previousPage')"
                :disabled="disabled || commandPage <= 1"
                grouped
                variant="segmented"
                @click="goToPrevious"
            />
        </div>

        <div class="page-controls-item">
            <button
                v-if="!isEditing"
                ref="pageDisplayRef"
                class="page-controls-display"
                :class="{'is-loading': !hasPages}"
                :disabled="disabled || totalPages === 0"
                :aria-busy="!hasPages ? 'true' : undefined"
                :style="pageDisplayStyle"
                @click="startEditing"
            >
                <span
                    v-if="!hasPages"
                    class="page-controls-skeleton"
                    aria-hidden="true"
                />
                <template v-else>
                    <span class="page-controls-current">
                        <span class="page-controls-current-primary">{{ pageIndicatorParts.primary }}</span>
                        <span
                            v-if="pageIndicatorParts.secondary"
                            class="page-controls-current-secondary"
                            >{{ pageIndicatorParts.secondary }}</span
                        >
                    </span>
                    <span
                        v-if="showTotalInDisplay"
                        class="page-controls-slash"
                        >/</span
                    >
                    <span
                        v-if="showTotalInDisplay"
                        class="page-controls-total"
                        >{{ totalPages }}</span
                    >
                </template>
            </button>
            <div
                v-else
                class="page-controls-display is-editing"
                :style="pageDisplayStyle"
            >
                <span class="page-controls-current">
                    <input
                        ref="pageInputRef"
                        v-model="pageInputValue"
                        class="page-controls-inline-input"
                        :inputmode="effectivePageLabels ? 'text' : 'numeric'"
                        @keydown.enter.prevent="closeByKeyboard(commitPageInput)"
                        @keydown.escape.prevent="closeByKeyboard(cancelEditing)"
                        @blur="commitPageInput"
                    />
                    <span
                        v-if="pageIndicatorParts.secondary"
                        class="page-controls-current-secondary"
                        >{{ pageIndicatorParts.secondary }}</span
                    >
                </span>
                <span
                    v-if="showTotalInDisplay"
                    :class="['page-controls-slash', {'is-hidden': !hasPages}]"
                    >/</span
                >
                <span
                    v-if="showTotalInDisplay"
                    :class="['page-controls-total', {'is-hidden': !hasPages}]"
                    >{{ totalPages }}</span
                >
            </div>
        </div>

        <div class="page-controls-item">
            <ToolbarButton
                icon="ph:caret-right"
                :tooltip="t('pageDropdown.nextPage')"
                :disabled="disabled || (totalPages > 0 && commandPage >= totalPages)"
                grouped
                variant="segmented"
                @click="goToNext"
            />
        </div>
        <div class="page-controls-item page-controls-item--edge">
            <ToolbarButton
                icon="ph:caret-double-right"
                :tooltip="t('pageDropdown.lastPage')"
                :disabled="disabled || totalPages === 0 || commandPage >= totalPages"
                grouped
                variant="segmented"
                @click="goToLast"
            />
        </div>
    </div>
</template>

<script setup lang="ts">
import {onClickOutside} from '@vueuse/core';
import type {TPdfViewMode} from '@contracts/shared';
import ToolbarButton from '@app/components/ToolbarButton.vue';
import {findPageByPageLabelInput, getPageIndicatorLayoutMetrics, type TDocumentPageLabelLookup} from '@app/modules/document-viewer/public';
import {
    getPdfPageDropdownIndicatorParts,
    getPdfPageDropdownInputLabel,
    resolvePdfPageDropdownDisplayPage,
    stepPdfPageDropdownCommand,
} from '@app/modules/pdf-viewer/engine/pdfPageDropdownModel';

const {t} = useTypedI18n();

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
const pageInputRef = ref<HTMLInputElement | null>(null);
const pageControlsRef = ref<HTMLElement | null>(null);
const pageDisplayRef = ref<HTMLButtonElement | null>(null);

const showTotalInDisplay = computed(() => true);
const hasPages = computed(() => totalPages > 0);
const commandPage = computed(() =>
    resolvePdfPageDropdownDisplayPage({
        currentPage,
        navigationPage,
        totalPages,
    }),
);
const displayPage = computed(() => commandPage.value);

const effectivePageLabels = computed<TDocumentPageLabelLookup>(() => {
    if (!pageLabels) {
        return null;
    }
    if (Array.isArray(pageLabels)) {
        return pageLabels.length === totalPages ? pageLabels : null;
    }
    return 'totalPages' in pageLabels && pageLabels.totalPages === totalPages ? pageLabels : null;
});

function getInputLabelForPage(page: number) {
    return getPdfPageDropdownInputLabel(page, effectivePageLabels.value);
}

function getCurrentInputLabel() {
    return getInputLabelForPage(displayPage.value);
}

watch(
    () => displayPage.value,
    () => {
        pageInputValue.value = getCurrentInputLabel();
    },
);

const pageIndicatorParts = computed(() => {
    return getPdfPageDropdownIndicatorParts({
        page: displayPage.value,
        pageLabels: effectivePageLabels.value,
        totalPages,
    });
});

const pageLayoutMetrics = computed(() => getPageIndicatorLayoutMetrics(totalPages, effectivePageLabels.value, showTotalInDisplay.value));

const pageDisplayStyle = computed(() => ({
    '--page-current-width-ch': `${pageLayoutMetrics.value.currentWidthCh}ch`,
    '--page-total-width-ch': `${pageLayoutMetrics.value.totalWidthCh}ch`,
    '--page-separator-width-ch': `${pageLayoutMetrics.value.separatorWidthCh}ch`,
    '--page-display-width-ch': `${pageLayoutMetrics.value.displayWidthCh}ch`,
}));

function startEditing() {
    if (disabled || totalPages === 0) {
        return;
    }
    isEditing.value = true;
    pageInputValue.value = getCurrentInputLabel();
    void nextTick(() => {
        pageInputRef.value?.focus();
        pageInputRef.value?.select();
    });
}

function cancelEditing() {
    isEditing.value = false;
    pageInputValue.value = getCurrentInputLabel();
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

function goToPrevious() {
    if (commandPage.value > 1) {
        const newPage = stepPdfPageDropdownCommand(commandPage.value, viewMode, totalPages, -1);
        if (newPage === commandPage.value) {
            return;
        }
        emit('goToPage', newPage);
    }
}

function goToNext() {
    if (totalPages <= 0 || commandPage.value < totalPages) {
        const newPage = stepPdfPageDropdownCommand(commandPage.value, viewMode, totalPages, 1);
        if (newPage === commandPage.value) {
            return;
        }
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
    const page = findPageByPageLabelInput(pageInputValue.value, totalPages, effectivePageLabels.value);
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
    {capture: true},
);
</script>

<style lang="scss" scoped>
@container (max-width: 520px) {
    .page-controls-item--edge {
        display: none;
    }

    .page-controls-item:nth-child(2) {
        --toolbar-segmented-radius-start: var(--app-toolbar-segmented-inner-radius);
    }

    .page-controls-item:nth-last-child(2) {
        --toolbar-segmented-radius-end: var(--app-toolbar-segmented-inner-radius);
    }
}

.page-controls-display {
    display: grid;
    grid-template-columns:
        minmax(0, 1fr)
        var(--page-separator-width-ch)
        var(--page-total-width-ch);
    align-items: center;
    padding: 0 0.5rem;
    width: min(
        var(--page-display-width-ch),
        var(--app-toolbar-app-menu-trigger-max-width),
        var(--app-toolbar-app-menu-trigger-max-viewport-width)
    );
    min-width: 0;
    height: var(--toolbar-control-height, 2.25rem);
    font-family: var(--app-font-mono);
    background: transparent;
    border: 1px solid transparent;
    border-radius: 0;
    cursor: pointer;
    box-sizing: border-box;

    @include transition-properties($ease-fast, background-color, border-color, box-shadow);
}

.page-controls-display:disabled {
    opacity: 0.5;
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
    height: var(--app-space-2xl);
    border-radius: var(--app-radius-full);
    background: color-mix(in oklab, var(--ui-text-muted) 22%, var(--ui-bg-muted) 78%);
    animation: page-controls-skeleton-pulse 1.2s ease-in-out infinite;
}

@keyframes page-controls-skeleton-pulse {
    0%,
    100% {
        opacity: 0.55;
    }

    50% {
        opacity: 1;
    }
}

html.app-low-graphics .page-controls-skeleton {
    animation: none;
}

@media (prefers-reduced-motion: reduce) {
    .page-controls-skeleton {
        animation: none;
    }
}

.page-controls-display:focus {
    outline: none;
}

.page-controls-display:focus-visible {
    box-shadow: inset 0 0 0 1px var(--app-toolbar-focus-ring);
}

.page-controls-display:not(.is-editing):hover:not(:disabled) {
    background-color: var(--app-toolbar-control-hover-bg);
    border-color: var(--app-toolbar-control-hover-border);
}

.page-controls-current,
.page-controls-total,
.page-controls-slash,
.page-controls-inline-input {
    font-size: var(--app-text-size-body);
    font-family: var(--app-font-mono);
    font-variant-numeric: tabular-nums;
    color: var(--ui-text);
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
    color: var(--ui-text);
    min-width: 0;

    @include app.truncate-single-line;
}

.page-controls-current-secondary {
    flex-shrink: 0;
}

.page-controls-current-secondary,
.page-controls-slash {
    color: var(--ui-text-dimmed);
    text-align: center;
}

.page-controls-slash.is-hidden,
.page-controls-total.is-hidden {
    visibility: hidden;
}

.page-controls-total {
    color: var(--ui-text-dimmed);
    text-align: left;
    min-width: var(--page-total-width-ch);
}

.page-controls-inline-input {
    font-family: inherit;
    background: transparent;
    border: none;
    outline: none;
    flex: 1 1 auto;
    text-align: right;
    padding: 0;
    min-width: 0;
    width: auto;
}
</style>
