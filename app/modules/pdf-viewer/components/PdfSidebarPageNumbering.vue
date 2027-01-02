<template>
    <div class="pdf-sidebar-pages-panel app-panel-scroll app-scrollbar">
        <AppCollapsible
            :open="isExpanded && !isDjvuMode"
            :default-open="false"
            :unmount-on-hide="false"
            class="pdf-sidebar-pages-collapsible"
            @update:open="handleExpandedUpdate"
        >
            <template #default="{ open }">
                <button
                    type="button"
                    class="pdf-sidebar-pages-disclosure"
                    :disabled="isDjvuMode"
                    :aria-expanded="open && !isDjvuMode ? 'true' : 'false'"
                >
                    <span class="pdf-sidebar-pages-disclosure-main">
                        <AppIcon
                            name="i-ph-hash"
                            class="pdf-sidebar-pages-disclosure-type-icon"
                        />
                        <span class="pdf-sidebar-pages-title">{{ t('pageNumbering.numberPages') }}</span>
                    </span>
                    <AppIcon
                        :name="open ? 'i-ph-caret-down' : 'i-ph-caret-up'"
                        class="pdf-sidebar-pages-disclosure-icon"
                    />
                </button>
            </template>

            <template #content>
                <div class="pdf-sidebar-pages-editor">
                    <div class="pdf-sidebar-pages-fields">
                        <div class="pdf-sidebar-pages-field">
                            <AppRadioGroup
                                v-model="numberingScope"
                                :name="scopeRadioName"
                                :legend="t('pageNumbering.applyTo')"
                                :aria-label="t('pageNumbering.applyTo')"
                                :items="numberingScopeOptions"
                                variant="card"
                                indicator="hidden"
                                size="xs"
                                class="pdf-sidebar-pages-scope"
                                legend-class="pdf-sidebar-pages-label"
                            />
                        </div>

                        <!--
                            Always present: typing a range already switches the scope
                            to it, and hiding the field for the other scopes moved
                            every control below it when the scope changed.
                        -->
                        <div class="pdf-sidebar-pages-field">
                            <AppFormField
                                :label="t('pageNumbering.pageRange')"
                                class="pdf-sidebar-pages-form-field"
                            >
                                <AppInput
                                    id="page-label-range-input"
                                    ref="rangeInput"
                                    :model-value="pageRangeText"
                                    class="pdf-sidebar-pages-control"
                                    size="xs"
                                    inputmode="numeric"
                                    :placeholder="t('pageNumbering.rangePlaceholder')"
                                    :color="rangeErrorMessage ? 'error' : 'primary'"
                                    :highlight="rangeErrorMessage.length > 0"
                                    :aria-invalid="rangeErrorMessage.length > 0 || undefined"
                                    aria-describedby="page-label-target-summary"
                                    @update:model-value="updateRangeText"
                                />
                            </AppFormField>
                        </div>

                        <div class="pdf-sidebar-pages-field">
                            <AppFormField
                                :label="t('pageNumbering.style')"
                                class="pdf-sidebar-pages-form-field"
                            >
                                <AppSelect
                                    id="page-label-style-input"
                                    v-model="pageLabelStyleSelectValue"
                                    :items="pageLabelStyleOptions"
                                    class="pdf-sidebar-pages-control"
                                    size="xs"
                                />
                            </AppFormField>
                        </div>

                        <div class="pdf-sidebar-pages-field">
                            <AppFormField
                                :label="t('pageNumbering.prefix')"
                                class="pdf-sidebar-pages-form-field"
                            >
                                <AppInput
                                    id="page-label-prefix-input"
                                    v-model="pageLabelPrefix"
                                    class="pdf-sidebar-pages-control"
                                    size="xs"
                                    :placeholder="t('pageNumbering.prefixPlaceholder')"
                                />
                            </AppFormField>
                        </div>

                        <div class="pdf-sidebar-pages-field">
                            <AppFormField
                                :label="t('pageNumbering.startAt')"
                                class="pdf-sidebar-pages-form-field"
                            >
                                <AppInputNumber
                                    id="page-label-start-input"
                                    :model-value="pageLabelStartNumber"
                                    class="pdf-sidebar-pages-stepper pdf-sidebar-pages-control"
                                    size="xs"
                                    :min="1"
                                    :step="1"
                                    :disabled="pageLabelStyle.length === 0"
                                    @update:model-value="handleStartNumberModelUpdate"
                                />
                            </AppFormField>
                        </div>
                    </div>

                    <div class="pdf-sidebar-pages-summary-row">
                        <span
                            id="page-label-target-summary"
                            :class="['pdf-sidebar-pages-selection-text', { 'pdf-sidebar-pages-selection-text--error': rangeErrorMessage }]"
                            >{{ rangeErrorMessage || targetSummary }}</span
                        >
                        <AppButton
                            size="xs"
                            variant="link"
                            color="neutral"
                            class="pdf-sidebar-pages-clear-button"
                            :disabled="totalPages <= 0"
                            @click="clearAll"
                        >
                            {{ t('pageNumbering.clear') }}
                        </AppButton>
                    </div>

                    <AppButton
                        size="xs"
                        variant="solid"
                        color="primary"
                        class="pdf-sidebar-pages-primary-button"
                        :disabled="applyTargetRange === null"
                        @click="applyToTargetRange"
                    >
                        <span class="pdf-sidebar-pages-button-label">{{ t('pageNumbering.applyNumbering') }}</span>
                    </AppButton>

                    <div class="pdf-sidebar-opening-page">
                        <div class="pdf-sidebar-opening-page-header">
                            <span class="pdf-sidebar-pages-label">{{ t('pageNumbering.openingPage') }}</span>
                            <AppButton
                                size="xs"
                                variant="link"
                                color="neutral"
                                class="pdf-sidebar-pages-clear-button"
                                data-testid="opening-page-reset-button"
                                :disabled="isDjvuMode || totalPages <= 0 || openingPage === null"
                                @click="resetOpeningPage"
                            >
                                {{ t('textReview.reset') }}
                            </AppButton>
                        </div>
                        <AppInputNumber
                            id="pdf-opening-page-input"
                            :model-value="openingPage ?? 1"
                            class="pdf-sidebar-pages-stepper pdf-sidebar-pages-control"
                            size="xs"
                            :min="1"
                            :max="Math.max(1, totalPages)"
                            :step="1"
                            :disabled="isDjvuMode || totalPages <= 0"
                            :aria-label="t('pageNumbering.openingPage')"
                            @update:model-value="handleOpeningPageModelUpdate"
                        />
                    </div>
                </div>
            </template>
        </AppCollapsible>
    </div>
</template>

<script setup lang="ts">
import { admitPdfPageLabelStartNumber, type IPdfPageLabelRange, type TPdfPageLabelStyle } from '@contracts/pdfPageLabels';
import type { IPdfPageRange } from '@app/types/pdfUi';
import {
    applyPageLabelRange,
    buildWholeDocumentPageLabelRanges,
    derivePageLabelRangesFromLabels,
    formatPageRange,
    normalizePageLabelRanges,
    PAGE_LABEL_SMALL_COMPATIBILITY_MAX_PAGES,
    parsePageRangeInput,
    type TDocumentPageLabelLookup,
} from '@app/modules/document-viewer/public/pageLabels';
import {
    createEmptyPageSelection,
    createRangePageSelection,
    iteratePageSelectionRanges,
    pageSelectionCount,
    type TPageSelection,
} from '@app/utils/pdfPageSelection';

type TNumberingScope = 'all' | 'range' | 'selection';

/**
 * What the user last set in this panel, bound to the selection object it
 * left the view with. Any other selection object means the selection changed
 * elsewhere, which ends the draft and moves the scope to that selection.
 */
interface INumberingTarget {
    scope: TNumberingScope;
    /** Typed or applied range text; `null` shows the selection's range. */
    rangeDraft: string | null;
    selection: TPageSelection | null;
}

interface IProps {
    totalPages: number;
    selectedPageSelection: TPageSelection | null;
    pageLabels?: TDocumentPageLabelLookup | undefined;
    pageLabelRanges?: IPdfPageLabelRange[] | undefined;
    openingPage?: number | null | undefined;
    isDjvuMode?: boolean | undefined;
}

const {
    isDjvuMode = false,
    openingPage = null,
    pageLabelRanges = undefined,
    pageLabels = undefined,
    selectedPageSelection,
    totalPages,
} = defineProps<IProps>();

const emit = defineEmits<{
    'update:selectedPageSelection': [selection: TPageSelection];
    'update:pageLabelRanges': [ranges: IPdfPageLabelRange[]];
    'update:openingPage': [page: number | null];
    clear: [];
}>();

const { t } = useTypedI18n();
const { presentNoticeToast } = useFailureToast();
const scopeRadioName = `page-label-scope-${useId()}`;

const isExpanded = ref(false);
const rangeInput = useTemplateRef<{ inputRef: HTMLInputElement | null }>('rangeInput');

function handleExpandedUpdate(next: boolean) {
    isExpanded.value = !isDjvuMode && next;
}

async function openPageNumbering() {
    if (isDjvuMode) {
        return;
    }
    isExpanded.value = true;
    await nextTick();
    rangeInput.value?.inputRef?.focus();
}

defineExpose({ openPageNumbering });

const target = shallowRef<INumberingTarget>({
    scope: 'all',
    rangeDraft: null,
    selection: null,
});
const pageLabelStyle = ref<'' | Exclude<TPdfPageLabelStyle, null>>('D');
const pageLabelPrefix = ref('');
const pageLabelStartNumber = ref(1);
const PAGE_LABEL_STYLE_PREFIX_ONLY_VALUE = '__prefix_only__';
const numberingScopeOptions = computed<
    Array<{
        value: TNumberingScope;
        label: string;
    }>
>(() => [
    {
        value: 'all',
        label: t('print.scopeAll', { count: totalPages }),
    },
    {
        value: 'range',
        label: t('print.scopeRange'),
    },
    {
        value: 'selection',
        label: t('pageNumbering.scopeSelection'),
    },
]);

const pageLabelStyleOptions = computed<
    Array<{
        value: Exclude<TPdfPageLabelStyle, null> | typeof PAGE_LABEL_STYLE_PREFIX_ONLY_VALUE;
        label: string;
    }>
>(() => [
    {
        value: 'D',
        label: t('pageNumbering.decimal'),
    },
    {
        value: 'r',
        label: t('pageNumbering.romanLower'),
    },
    {
        value: 'R',
        label: t('pageNumbering.romanUpper'),
    },
    {
        value: 'a',
        label: t('pageNumbering.lettersLower'),
    },
    {
        value: 'A',
        label: t('pageNumbering.lettersUpper'),
    },
    {
        value: PAGE_LABEL_STYLE_PREFIX_ONLY_VALUE,
        label: t('pageNumbering.prefixOnly'),
    },
]);
const pageLabelStyleSelectValue = computed({
    get: () => (pageLabelStyle.value === '' ? PAGE_LABEL_STYLE_PREFIX_ONLY_VALUE : pageLabelStyle.value),
    set: (value: string) => {
        pageLabelStyle.value = value === PAGE_LABEL_STYLE_PREFIX_ONLY_VALUE ? '' : normalizePageLabelStyleSelectValue(value);
        handleStartNumberModelUpdate(pageLabelStartNumber.value);
    },
});

const normalizedPageLabelRanges = computed(() =>
    normalizePageLabelRanges(
        pageLabelRanges ??
            (Array.isArray(pageLabels) && totalPages <= PAGE_LABEL_SMALL_COMPATIBILITY_MAX_PAGES && pageLabels.length === totalPages
                ? derivePageLabelRangesFromLabels(pageLabels, totalPages)
                : []),
        totalPages,
    ),
);

function normalizePageLabelStyleSelectValue(value: string): Exclude<TPdfPageLabelStyle, null> {
    return value === 'D' || value === 'r' || value === 'R' || value === 'a' || value === 'A' ? value : 'D';
}

const selectionCount = computed(() => (selectedPageSelection ? pageSelectionCount(selectedPageSelection) : 0));

/** The selection as one contiguous range, or `null` when it is empty or has gaps. */
const selectionRange = computed<IPdfPageRange | null>(() => {
    if (!selectedPageSelection) {
        return null;
    }
    const ranges = iteratePageSelectionRanges(selectedPageSelection);
    const first = ranges.next();
    return first.done || !ranges.next().done
        ? null
        : {
              startPage: first.value.startPage,
              endPage: first.value.endPage,
          };
});

const isTargetCurrent = computed(() => target.value.selection === selectedPageSelection);

const numberingScope = computed<TNumberingScope>({
    get: () => {
        if (isTargetCurrent.value) {
            return target.value.scope;
        }
        return selectionCount.value > 0 ? 'selection' : 'all';
    },
    set: (scope) => {
        target.value = {
            scope,
            rangeDraft: isTargetCurrent.value ? target.value.rangeDraft : null,
            selection: selectedPageSelection,
        };
    },
});

const pageRangeText = computed(() => {
    const draft = isTargetCurrent.value ? target.value.rangeDraft : null;
    if (draft !== null) {
        return draft;
    }
    return selectionRange.value ? formatPageRange(selectionRange.value) : '';
});

const manualRange = computed(() => parsePageRangeInput(pageRangeText.value, totalPages));

const allPagesRange = computed<IPdfPageRange | null>(() => {
    if (totalPages <= 0) {
        return null;
    }

    return {
        startPage: 1,
        endPage: totalPages,
    };
});

const applyTargetRange = computed(() => {
    if (numberingScope.value === 'all') {
        return allPagesRange.value;
    }

    if (numberingScope.value === 'range') {
        return pageRangeText.value.trim().length > 0 ? manualRange.value : null;
    }

    return selectionRange.value;
});

const targetSummary = computed(() => {
    if (numberingScope.value === 'all') {
        if (totalPages <= 0) {
            return t('pageNumbering.targetNone');
        }
        return t('pageNumbering.targetAllPages', { count: totalPages });
    }

    if (numberingScope.value === 'range') {
        if (!pageRangeText.value.trim()) {
            return t('pageNumbering.rangeError');
        }
        if (manualRange.value === null) {
            return t('pageNumbering.rangeError');
        }

        return t('pageNumbering.targetPages', { range: formatPageRange(manualRange.value) });
    }

    if (selectionCount.value === 0) {
        return t('pageNumbering.targetNone');
    }

    if (selectionRange.value === null) {
        return t('pageNumbering.targetUnavailableNonContiguous');
    }

    const rangeText = formatPageRange(selectionRange.value);
    return t('pageNumbering.targetSelectedPages', { range: rangeText });
});

const rangeErrorMessage = computed(() => {
    if (numberingScope.value !== 'range') {
        return '';
    }

    if (!pageRangeText.value.trim()) {
        return '';
    }

    if (manualRange.value !== null) {
        return '';
    }

    return t('pageNumbering.rangeError');
});

function handleStartNumberModelUpdate(value: number | null | undefined) {
    if (typeof value !== 'number' || !Number.isFinite(value)) {
        return;
    }
    const admitted = admitPdfPageLabelStartNumber(getConfiguredPageLabelStyle(), value);
    pageLabelStartNumber.value = admitted;
    if (admitted !== value) {
        presentNoticeToast({
            tone: 'warning',
            title: t('pageNumbering.startAdjusted', { value: admitted }),
        });
    }
}

/**
 * Makes `range` (or nothing, for `null`) the view's selection and returns the
 * selection object the view holds afterwards.
 */
function selectRange(range: IPdfPageRange | null): TPageSelection | null {
    const isUnchanged =
        range === null
            ? selectionCount.value === 0
            : selectionRange.value?.startPage === range.startPage && selectionRange.value.endPage === range.endPage;
    if (isUnchanged && selectedPageSelection) {
        return selectedPageSelection;
    }
    const selection =
        range === null ? createEmptyPageSelection(totalPages) : createRangePageSelection(totalPages, range.startPage, range.endPage);
    emit('update:selectedPageSelection', selection);
    return selection;
}

/** The range field's input: keeps the text and selects every valid range as it is typed. */
function updateRangeText(text: string) {
    if (!text.trim()) {
        const scope = numberingScope.value === 'range' ? (selectionRange.value === null ? 'all' : 'selection') : numberingScope.value;
        target.value = {
            scope,
            rangeDraft: text,
            selection: selectRange(null),
        };
        return;
    }
    const range = parsePageRangeInput(text, totalPages);
    target.value = {
        scope: 'range',
        rangeDraft: text,
        selection: range === null ? selectedPageSelection : selectRange(range),
    };
}

function getConfiguredPageLabelStyle(): TPdfPageLabelStyle {
    return pageLabelStyle.value === '' ? null : pageLabelStyle.value;
}

function getConfiguredPageLabelRange(startPage: number): IPdfPageLabelRange {
    return {
        startPage,
        style: getConfiguredPageLabelStyle(),
        prefix: pageLabelPrefix.value,
        startNumber: pageLabelStartNumber.value,
    };
}

function applyPageLabelsToWholeDocument() {
    emit(
        'update:pageLabelRanges',
        buildWholeDocumentPageLabelRanges(totalPages, {
            style: getConfiguredPageLabelStyle(),
            prefix: pageLabelPrefix.value,
            startNumber: pageLabelStartNumber.value,
        }),
    );
}

function applyPageLabelsToRange(range: IPdfPageRange) {
    if (totalPages <= 0) {
        return;
    }
    emit('update:pageLabelRanges', applyPageLabelRange(totalPages, normalizedPageLabelRanges.value, range, getConfiguredPageLabelRange(1)));
}

function applyToTargetRange() {
    if (applyTargetRange.value === null) {
        return;
    }

    const targetRange = applyTargetRange.value;
    const scope = numberingScope.value;
    if (scope === 'all') {
        target.value = {
            scope,
            rangeDraft: null,
            selection: selectRange(null),
        };
        applyPageLabelsToWholeDocument();
        return;
    }

    target.value = {
        scope,
        rangeDraft: formatPageRange(targetRange),
        selection: selectRange(targetRange),
    };
    applyPageLabelsToRange(targetRange);
}

/** Clears the selection through the parent; an empty selection shows all pages. */
function clearAll() {
    target.value = {
        scope: 'all',
        rangeDraft: null,
        selection: selectedPageSelection,
    };
    emit('clear');
}

function handleOpeningPageModelUpdate(value: number | null | undefined) {
    if (isDjvuMode || totalPages <= 0) {
        return;
    }
    if (value === null || value === undefined || !Number.isFinite(value)) {
        emit('update:openingPage', null);
        return;
    }
    const clamped = Math.min(totalPages, Math.max(1, Math.trunc(value)));
    emit('update:openingPage', clamped <= 1 ? null : clamped);
}

function resetOpeningPage() {
    if (isDjvuMode || totalPages <= 0 || openingPage === null) {
        return;
    }
    emit('update:openingPage', null);
}
</script>

<style scoped>
/* In a short window the panel shrinks, leaving the thumbnail rail its
   minimum height, and scrolls so Apply numbering stays in reach. */
.pdf-sidebar-pages-panel {
    flex: 0 1 auto;
    border-block-start: var(--app-hairline-height) solid var(--app-sidebar-border);
    background: var(--app-sidebar-bg);
    padding: var(--app-space-lg) var(--app-sidebar-content-padding);
    display: flex;
    flex-direction: column;
    gap: var(--app-sidebar-row-gap);
}

.pdf-sidebar-pages-collapsible {
    display: flex;
    flex-direction: column;
    gap: var(--app-sidebar-row-gap);
}

/* Prevent a closed collapsible from re-triggering its exit animation and
   forcing synchronous layout when the parent sidebar toggles display. */
.pdf-sidebar-pages-collapsible :deep([data-state='closed']) {
    animation: none;
}

.pdf-sidebar-pages-disclosure {
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-sidebar-row-gap);
    border: none;
    border-radius: var(--app-control-radius);
    background: transparent;
    color: var(--app-text);
    padding: var(--app-space-6xl) var(--app-sidebar-content-padding);
    min-block-size: var(--app-control-height-md);
    text-align: start;
    cursor: pointer;
    overflow-wrap: anywhere;
}

.pdf-sidebar-pages-disclosure-main {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-3xl);
    min-width: 0;
}

.pdf-sidebar-pages-disclosure:not(:disabled):hover {
    background: var(--app-sidebar-control-hover-bg);
}

.pdf-sidebar-pages-disclosure:disabled {
    opacity: var(--app-opacity-disabled);
    cursor: default;
}

.pdf-sidebar-pages-disclosure[aria-expanded='true'] {
    color: var(--app-primary);
}

.pdf-sidebar-pages-disclosure-icon {
    width: var(--app-control-icon-sm);
    height: var(--app-control-icon-sm);
    color: var(--app-text-muted);
    flex-shrink: 0;
}

.pdf-sidebar-pages-disclosure-type-icon {
    width: var(--app-control-icon-sm);
    height: var(--app-control-icon-sm);
    flex-shrink: 0;
}

.pdf-sidebar-pages-editor {
    display: flex;
    flex-direction: column;
    gap: var(--app-sidebar-row-gap);
    padding: 0 var(--app-space-sm) var(--app-space-3xl);
}

.pdf-sidebar-pages-title {
    margin: 0;
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-medium);
    color: inherit;
}

.pdf-sidebar-pages-fields {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-lg);
}

.pdf-sidebar-pages-field {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-sm);
    min-width: 0;
}

.pdf-sidebar-pages-control {
    width: 100%;
}

.pdf-sidebar-pages-scope {
    --app-radio-fieldset-gap: var(--app-space-sm);
    --app-radio-item-padding: var(--app-space-sm) var(--app-space-lg);
    --app-radio-item-radius: var(--app-radius-xs);
    --app-radio-item-bg: var(--app-bg-elevated);
    --app-radio-item-cursor: pointer;
    --app-radio-label-size: var(--app-font-size-xs);
    --app-radio-label-weight: 400;
    --app-radio-label-line-height: var(--app-line-height-xs);
    --app-radio-label-overflow-wrap: break-word;
}

.pdf-sidebar-pages-label,
:deep(.pdf-sidebar-pages-label) {
    font-size: var(--app-text-size-meta);
    color: var(--app-text-muted);
}

.pdf-sidebar-pages-form-field {
    --app-form-field-label-size: var(--app-text-size-meta);
    --app-form-field-label-color: var(--app-text-muted);
}

/* The summary owns the row and always holds two caption lines, so Clear stays
   pinned to the inline end and the row keeps its height as the range grows. */
.pdf-sidebar-pages-summary-row {
    display: flex;
    align-items: flex-start;
    gap: var(--app-space-md);
}

.pdf-sidebar-pages-selection-text {
    display: -webkit-box;
    flex: 1 1 0;
    min-width: 0;
    block-size: 2lh;
    overflow: hidden;
    font-size: var(--app-sidebar-caption-font-size);
    color: var(--app-text-muted);
    line-height: 1.3;
    overflow-wrap: anywhere;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
}

.pdf-sidebar-pages-clear-button {
    flex-shrink: 0;
    margin-inline-start: auto;
    font-size: var(--app-sidebar-caption-font-size);
    padding: 0;
}

.pdf-sidebar-pages-primary-button {
    width: 100%;
    min-block-size: var(--app-control-height-sm);
    justify-content: center;
    text-align: center;
    white-space: nowrap;
}

.pdf-sidebar-pages-button-label {
    display: block;
    width: 100%;
    text-align: center;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.pdf-sidebar-pages-selection-text--error {
    color: var(--app-error);
}

.pdf-sidebar-opening-page {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-sm);
    border-top: 1px solid var(--app-border);
    padding-top: var(--app-space-md);
}

.pdf-sidebar-opening-page-header {
    display: flex;
    align-items: center;
    gap: var(--app-space-md);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) {
    html[data-shell-runtime='browser'] .pdf-sidebar-pages-panel {
        --app-input-min-height: var(--app-compact-touch-target);
        --app-input-number-min-height: var(--app-compact-touch-target);
        --app-select-min-height: var(--app-compact-touch-target);
        --app-radio-item-min-height: var(--app-compact-touch-target);
        --app-radio-item-align: center;
        --app-radio-label-white-space: normal;
        --app-radio-label-overflow-wrap: anywhere;
        --app-button-label-white-space: normal;
        --app-button-label-overflow: visible;
        --app-button-label-overflow-wrap: anywhere;
        --app-button-label-text-overflow: clip;

        .pdf-sidebar-pages-disclosure,
        .pdf-sidebar-pages-clear-button,
        .pdf-sidebar-pages-primary-button {
            min-inline-size: var(--app-compact-touch-target);
            min-block-size: var(--app-compact-touch-target);
            align-items: center;
        }

        .pdf-sidebar-pages-disclosure,
        .pdf-sidebar-pages-primary-button,
        .pdf-sidebar-pages-button-label {
            white-space: normal;
            overflow: visible;
            overflow-wrap: anywhere;
            text-overflow: clip;
        }

        .pdf-sidebar-pages-selection-text {
            display: block;
            block-size: auto;
            overflow: visible;
            -webkit-line-clamp: unset;
        }

        .pdf-sidebar-pages-stepper {
            --app-input-number-padding-inline: calc(var(--app-compact-touch-target) + var(--app-space-sm));
            --app-input-number-button-size: var(--app-compact-touch-target);
        }
    }
}
</style>
