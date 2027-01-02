<template>
    <AppModal
        v-model:open="open"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
        :title="t('toolbar.print')"
        content-class="print-dialog"
    >
        <template #description>
            <span class="app-visually-hidden">
                {{ t('print.dialogDescription') }}
            </span>
        </template>

        <template #body>
            <form
                :id="formId"
                class="print-layout"
                @submit.prevent="handleSubmit"
            >
                <PdfPageScopeRadioGroup
                    v-model:scope="scope"
                    v-model:range-input="rangeInput"
                    :legend="t('sidebar.pages')"
                    :items="scopeOptions"
                    :range-label="t('print.scopeRange')"
                    :placeholder="t('print.rangePlaceholder')"
                    :invalid="rangeError !== null"
                    :described-by="summaryId"
                    @range-blur="rangeTouched = true"
                />

                <div
                    v-if="supportsAdvancedPrintOptions !== false"
                    class="print-options"
                >
                    <!--
                        Two of the three tracks go to the layout column: its
                        option names run to 289px in Dutch and 288px in Russian,
                        while no locale's orientation name passes 101px.
                    -->
                    <div
                        v-for="group in advancedOptionGroups"
                        :key="group.id"
                        class="print-option-group"
                        role="group"
                        :aria-label="group.label"
                        :class="group.columnClass"
                    >
                        <p class="print-option-title">
                            {{ group.label }}
                        </p>
                        <div class="print-option-list">
                            <!--
                                The option text goes in the default slot, not `label`: the
                                button theme's label slot is `truncate`, whose `nowrap` makes
                                the button's min-content width the whole option name. A grid
                                item that wide escapes its `1fr` column and paints over the
                                next one, which is what the longer non-English option names do.
                            -->
                            <AppButton
                                v-for="option in group.options"
                                :key="option.value"
                                color="neutral"
                                variant="ghost"
                                :aria-pressed="option.selected"
                                :class="optionButtonClass"
                                @click="option.select"
                            >
                                {{ option.label }}
                            </AppButton>
                        </div>
                    </div>
                </div>

                <p
                    :id="summaryId"
                    aria-live="polite"
                    class="print-caption print-summary"
                    :class="{ 'is-error': rangeError }"
                >
                    {{ rangeError ?? printSummary }}
                </p>

                <p class="print-caption">
                    {{ t('print.systemDialogHint') }}
                </p>

                <p
                    v-if="status"
                    role="status"
                    class="print-caption print-status"
                    >{{ status }}</p
                >
            </form>
        </template>

        <template #footer>
            <AppButton
                v-if="!isCompactViewport"
                color="neutral"
                variant="ghost"
                :label="t('common.cancel')"
                @click="open = false"
            />
            <AppButton
                type="submit"
                :form="formId"
                color="primary"
                :class="isCompactViewport ? 'app-compact-action' : undefined"
                class="print-submit"
                :disabled="!canSubmit"
            >
                <span class="print-submit-content">
                    <AppIcon
                        :name="isPreparing ? 'i-ph-circle-notch' : 'i-ph-printer'"
                        :class="['print-submit-icon', { 'app-spin': isPreparing }]"
                        aria-hidden="true"
                    />
                    <span>{{ t('menu.print') }}</span>
                </span>
            </AppButton>
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import { useBackDismissal } from '@app/composables/androidBackStack';
import { whenever } from '@vueuse/core';
import PdfPageScopeRadioGroup from '@app/modules/pdf-viewer/components/PdfPageScopeRadioGroup.vue';
import type { TPdfViewMode } from '@contracts/shared';
import { parsePrintPageRangeSelectionInput, type TPrintOrientation } from '@app/utils/pdfPrintShared';
import { usePdfPageScopeSelection, type TPdfPageScope } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfPageScopeSelection';
import type { TPageSelection } from '@pdf-core/pdfPageSelection';
import { pageSelectionCount } from '@pdf-core/pdfPageSelection';
import type { TDocumentPageLabelLookup } from '@app/modules/document-viewer/public/pageLabels';

const open = defineModel<boolean>('open', { required: true });
const { isCompactViewport } = useCompactViewport();
useBackDismissal(
    () => open.value && isCompactViewport.value,
    () => {
        open.value = false;
    },
);

const {
    currentPage,
    defaultViewMode,
    isPreparing,
    pageLabels = null,
    selectedPageSelection = null,
    selectedPages,
    totalPages,
    supportsAdvancedPrintOptions,
    supportsFirstPageSinglePrintLayout = true,
} = defineProps<{
    totalPages: number;
    currentPage: number;
    pageLabels?: TDocumentPageLabelLookup;
    selectedPages: number[];
    selectedPageSelection?: TPageSelection | null | undefined;
    defaultViewMode: TPdfViewMode;
    isPreparing: boolean;
    status: string | null;
    supportsAdvancedPrintOptions?: boolean;
    supportsFirstPageSinglePrintLayout?: boolean;
}>();

const emit = defineEmits<{
    submit: [
        payload: {
            pageSelection?: TPageSelection;
            viewMode: TPdfViewMode;
            orientation: TPrintOrientation;
        },
    ];
}>();

const { t } = useTypedI18n();

const formId = useId();
const summaryId = useId();

// Option buttons shrink to their column and wrap a long name (some locales
// name an option with one unbreakable compound word, which only
// `overflow-wrap: anywhere` breaks) left-aligned, not centred.
const optionButtonClass = computed(() => ['app-choice-toggle print-option', { 'is-compact': isCompactViewport.value }]);

const viewMode = ref<TPdfViewMode>('single');
const orientation = ref<TPrintOrientation>('auto');

const rangeSelection = computed(() => parsePrintPageRangeSelectionInput(rangeInput.value, totalPages));
const {
    rangeInput,
    currentPageCaption,
    normalizedSelectedPageSelection,
    rangeTouched,
    resolveScopedPageSelection,
    resetScopeForOpen,
    scope,
} = usePdfPageScopeSelection({
    currentPage: () => currentPage,
    pageLabels: () => pageLabels,
    formatPdfPage: (page) => t('common.pdfPage', { page }),
    resolveRangeSelection: () => rangeSelection.value,
    selectedPageSelection: () => selectedPageSelection ?? null,
    selectedPages: () => selectedPages,
    totalPages: () => totalPages,
});

const scopeOptions = computed(() => {
    const options: Array<{
        value: TPdfPageScope;
        label: string;
    }> = [
        {
            value: 'all',
            label: t('print.scopeAll', { count: totalPages }),
        },
        {
            value: 'current',
            label: t('print.scopeCurrent', { page: currentPageCaption.value }),
        },
    ];

    if (pageSelectionCount(normalizedSelectedPageSelection.value) > 0) {
        options.push({
            value: 'selected',
            label: t('print.scopeSelected', { count: pageSelectionCount(normalizedSelectedPageSelection.value) }),
        });
    }

    options.push({
        value: 'range',
        label: t('print.scopeRange'),
    });

    return options;
});

const rangeError = computed(() =>
    scope.value === 'range' && rangeTouched.value && rangeInput.value.trim().length > 0 && rangeSelection.value === null
        ? t('print.invalidRange')
        : null,
);

const printPageCount = computed(() => {
    if (scope.value === 'all') {
        return totalPages;
    }
    if (scope.value === 'current') {
        return totalPages > 0 ? 1 : 0;
    }
    if (scope.value === 'selected') {
        return pageSelectionCount(normalizedSelectedPageSelection.value);
    }
    return rangeSelection.value ? pageSelectionCount(rangeSelection.value) : 0;
});

const layoutOptions = computed<
    Array<{
        value: TPdfViewMode;
        label: string;
    }>
>(() => {
    const options: Array<{
        value: TPdfViewMode;
        label: string;
    }> = [
        {
            value: 'single',
            label: t('print.layoutSingle'),
        },
        {
            value: 'facing',
            label: t('print.layoutFacing'),
        },
        {
            value: 'facing-first-single',
            label: t('print.layoutFacingFirstSingle'),
        },
    ];

    return options.filter((option) => option.value !== 'facing-first-single' || supportsFirstPageSinglePrintLayout);
});

const orientationOptions = computed<
    Array<{
        value: TPrintOrientation;
        label: string;
    }>
>(() => [
    {
        value: 'auto',
        label: t('settings.uiScaleAuto'),
    },
    {
        value: 'portrait',
        label: t('print.orientationPortrait'),
    },
    {
        value: 'landscape',
        label: t('print.orientationLandscape'),
    },
]);

interface IPrintOptionGroup {
    id: 'layout' | 'orientation';
    label: string;
    columnClass: string;
    options: Array<{
        value: string;
        label: string;
        selected: boolean;
        select: () => void;
    }>;
}

const advancedOptionGroups = computed<IPrintOptionGroup[]>(() => [
    {
        id: 'layout',
        label: t('zoom.sectionLayout'),
        columnClass: 'print-option-group--wide',
        options: layoutOptions.value.map((option) => ({
            value: option.value,
            label: option.label,
            selected: viewMode.value === option.value,
            select: () => {
                viewMode.value = option.value;
            },
        })),
    },
    {
        id: 'orientation',
        label: t('print.orientationLabel'),
        columnClass: '',
        options: orientationOptions.value.map((option) => ({
            value: option.value,
            label: option.label,
            selected: orientation.value === option.value,
            select: () => {
                orientation.value = option.value;
            },
        })),
    },
]);

const printSummary = computed(() =>
    t('print.summary', {
        count: printPageCount.value,
        layout: layoutOptions.value.find((option) => option.value === viewMode.value)?.label ?? t('print.layoutSingle'),
        orientation: orientationOptions.value.find((option) => option.value === orientation.value)?.label ?? t('settings.uiScaleAuto'),
    }),
);

const canSubmit = computed(() => totalPages > 0 && !isPreparing && (scope.value !== 'range' || rangeSelection.value !== null));

function handleSubmit() {
    if (!open.value || !canSubmit.value) {
        return;
    }
    const pageSelection = resolveScopedPageSelection();
    if (pageSelection === null) {
        rangeTouched.value = true;
        return;
    }

    emit('submit', {
        ...(pageSelection !== undefined ? { pageSelection } : {}),
        viewMode: viewMode.value,
        orientation: orientation.value,
    });
}

whenever(open, () => {
    resetScopeForOpen();
    viewMode.value =
        supportsAdvancedPrintOptions === false || (defaultViewMode === 'facing-first-single' && !supportsFirstPageSinglePrintLayout)
            ? 'single'
            : defaultViewMode;
    orientation.value = 'auto';
});
</script>

<style scoped>
/* The default dialog leaves each option column ~209px and wraps the longest
   layout names; this width with the 2:1 column split gives the layout column
   ~327px, enough for every locale's option names on one line. */
:global(.print-dialog) {
    max-width: var(--app-print-dialog-max-width);
}

.print-layout {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-12xl);
    container-type: inline-size;
}

.print-options {
    display: grid;
    gap: var(--app-space-12xl);
    padding-block: var(--app-space-12xl);
    border-block: var(--app-hairline-height) solid var(--app-border);
}

@media (width >= 40rem) {
    .print-options {
        grid-template-columns: repeat(3, minmax(0, 1fr));
    }

    .print-option-group--wide {
        grid-column: span 2 / span 2;
    }
}

.print-option-group {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    min-width: 0;
}

.print-option-title {
    margin: 0;
    color: var(--app-text-highlighted);
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-semibold);
}

.print-option-list {
    display: grid;
    gap: var(--app-space-3xs);
}

.print-option {
    justify-content: flex-start;
    min-width: 0;
    overflow-wrap: anywhere;
    text-align: start;
    font-size: var(--app-text-size-body-sm);
}

@media not (forced-colors: active) {
    .print-option.app-choice-toggle[aria-pressed='true']:enabled {
        color: var(--app-primary);
        background: var(--app-control-active-bg);
        box-shadow: inset var(--app-drop-indicator-height) 0 var(--app-primary);
        outline-color: var(--app-primary);
    }
}

.print-option.is-compact {
    min-height: var(--app-compact-touch-target);
}

.print-caption {
    margin: 0;
    color: var(--app-text-muted);
    font-size: var(--app-font-size-xs);
    line-height: var(--app-line-height-xs);
}

.print-summary {
    font-size: var(--app-text-size-body-sm);
    color: var(--app-text);
}

.print-caption.is-error {
    color: var(--app-error);
}

@container (width < 27rem) {
    .print-summary {
        min-block-size: 2lh;
    }
}

.print-status {
    color: var(--app-primary);
}

.print-submit {
    justify-content: center;
}

.print-submit-content {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: var(--app-space-3xl);
}

.print-submit-icon {
    flex-shrink: 0;
    width: var(--app-control-icon-sm);
    height: var(--app-control-icon-sm);
}
</style>
