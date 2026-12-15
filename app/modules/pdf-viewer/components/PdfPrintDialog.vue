<template>
    <UModal
        v-model:open="open"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
        :title="t('print.title')"
        :ui="dialogUi"
    >
        <template #description>
            <span class="sr-only">
                {{ t('print.dialogDescription') }}
            </span>
        </template>

        <template #body>
            <div class="@container flex flex-col gap-4">
                <PdfPageScopeRadioGroup
                    v-model:scope="scope"
                    v-model:range-input="rangeInput"
                    :legend="t('print.scopeLabel')"
                    :items="scopeOptions"
                    :range-label="t('print.scopeRange')"
                    :placeholder="t('print.rangePlaceholder')"
                    :invalid="rangeError !== null"
                    :described-by="summaryId"
                    @range-blur="rangeTouched = true"
                />

                <div
                    v-if="supportsAdvancedPrintOptions !== false"
                    class="grid gap-4 sm:grid-cols-3"
                >
                    <!--
                        Two of the three tracks go to the layout column: its
                        option names run to 289px in Dutch and 288px in Russian,
                        while no locale's orientation name passes 101px.
                    -->
                    <div
                        v-for="group in advancedOptionGroups"
                        :key="group.id"
                        class="flex min-w-0 flex-col gap-2"
                        :class="group.columnClass"
                    >
                        <p class="m-0 text-xs text-muted">
                            {{ group.label }}
                        </p>
                        <div class="grid gap-2">
                            <!--
                                The option text goes in the default slot, not `label`: the
                                button theme's label slot is `truncate`, whose `nowrap` makes
                                the button's min-content width the whole option name. A grid
                                item that wide escapes its `1fr` column and paints over the
                                next one, which is what the longer non-English option names do.
                            -->
                            <UButton
                                v-for="option in group.options"
                                :key="option.value"
                                color="neutral"
                                variant="outline"
                                :aria-pressed="option.selected"
                                :class="optionButtonClass"
                                @click="option.select"
                            >
                                {{ option.label }}
                            </UButton>
                        </div>
                    </div>
                </div>

                <p
                    :id="summaryId"
                    class="m-0 text-xs @max-[27rem]:[min-block-size:2lh]"
                    :class="rangeError ? 'text-error' : 'text-muted'"
                >
                    {{ rangeError ?? printSummary }}
                </p>

                <p class="m-0 text-xs text-muted">
                    {{ t('print.systemDialogHint') }}
                </p>

                <p class="m-0 min-h-5 text-xs text-muted">
                    {{ status || '\u00A0' }}
                </p>
            </div>
        </template>

        <template #footer>
            <UButton
                v-if="!isCompactViewport"
                color="neutral"
                variant="outline"
                :label="t('common.cancel')"
                @click="open = false"
            />
            <UButton
                color="primary"
                :class="
                    isCompactViewport
                        ? 'w-full min-h-[var(--app-compact-touch-target)] justify-center whitespace-normal text-center'
                        : undefined
                "
                class="justify-center"
                :disabled="!canSubmit"
                @click="handleSubmit"
            >
                <span class="inline-flex items-center justify-center gap-2">
                    <UIcon
                        :name="isPreparing ? 'i-ph-circle-notch' : 'i-ph-printer'"
                        :class="['size-4 shrink-0', { 'animate-spin motion-reduce:animate-none': isPreparing }]"
                        aria-hidden="true"
                    />
                    <span>{{ t('print.action') }}</span>
                </span>
            </UButton>
        </template>
    </UModal>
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
    selectedPageSelection = null,
    selectedPages,
    totalPages,
    supportsAdvancedPrintOptions,
    supportsFirstPageSinglePrintLayout = true,
} = defineProps<{
    totalPages: number;
    currentPage: number;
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

const summaryId = useId();

// The default modal is `max-w-lg`, which leaves each option column ~209px and
// wraps the longest layout names. `max-w-xl` plus the 2:1 column split gives the
// layout column ~327px, enough for every locale's option names on one line.
const dialogUi = {
    content: 'max-w-xl',
} as const;

// `min-w-0` lets the button shrink to its column and `text-start` overrides the
// centring a `<button>` applies to the extra lines a wrapped name produces.
// `wrap-anywhere` rather than `break-words`: only `overflow-wrap: anywhere`
// shrinks the text's min-content width, so a locale that names an option with
// one unbreakable compound word wraps it instead of spilling past the button.
const optionButtonClass = computed(() => [
    'app-choice-toggle min-w-0 justify-start wrap-anywhere text-start',
    isCompactViewport.value ? 'min-h-[var(--app-compact-touch-target)]' : '',
]);

const viewMode = ref<TPdfViewMode>('single');
const orientation = ref<TPrintOrientation>('auto');

const rangeSelection = computed(() => parsePrintPageRangeSelectionInput(rangeInput.value, totalPages));
const { rangeInput, normalizedSelectedPageSelection, rangeTouched, resolveScopedPageSelection, resetScopeForOpen, scope } =
    usePdfPageScopeSelection({
        currentPage: () => currentPage,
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
            label: t('print.scopeCurrent', { page: currentPage }),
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
        label: t('print.orientationAuto'),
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
        label: t('print.layoutLabel'),
        columnClass: 'sm:col-span-2',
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
        orientation: orientationOptions.value.find((option) => option.value === orientation.value)?.label ?? t('print.orientationAuto'),
    }),
);

const canSubmit = computed(() => totalPages > 0 && !isPreparing && (scope.value !== 'range' || rangeSelection.value !== null));

function handleSubmit() {
    const pageSelection = resolveScopedPageSelection();
    if (!canSubmit.value || pageSelection === null) {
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
