<template>
    <UModal
        v-model:open="open"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
        :title="t('crop.dialogTitle')"
        :ui="{ content: 'sm:max-w-lg', footer: 'justify-between' }"
    >
        <template #description>
            <span class="sr-only">
                {{ t('crop.dialogDescription') }}
            </span>
        </template>

        <template #body>
            <div class="@container flex flex-col gap-4">
                <div
                    v-if="loading"
                    class="flex min-h-56 items-center justify-center rounded-lg border border-default bg-elevated/40 px-4 text-center text-sm text-muted"
                >
                    {{ t('common.loading') }}
                </div>

                <template v-else>
                    <div class="flex flex-col gap-4 @min-[20rem]:flex-row">
                        <div class="crop-preview-container">
                            <div
                                class="crop-preview-page"
                                :style="previewPageStyle"
                            >
                                <div
                                    v-if="previewCurrentStyle"
                                    class="crop-preview-current"
                                    :style="previewCurrentStyle"
                                />
                                <div
                                    class="crop-preview-area"
                                    :style="previewAreaStyle"
                                />
                            </div>
                        </div>

                        <div class="flex min-w-0 flex-1 flex-col gap-2">
                            <p class="m-0 mb-0.5 text-xs text-muted">
                                {{ t('crop.margins') }}
                            </p>

                            <UFormField
                                v-for="field in marginFields"
                                :key="field.side"
                                :label="field.label"
                                orientation="horizontal"
                                :ui="marginFieldUi"
                            >
                                <UInputNumber
                                    :model-value="field.modelValue"
                                    :step="currentStep"
                                    :min="0"
                                    :format-options="displayNumberFormatOptions"
                                    :increment="false"
                                    :decrement="false"
                                    class="w-full"
                                    @update:model-value="updateMargin(field.side, $event)"
                                />
                            </UFormField>
                        </div>
                    </div>

                    <URadioGroup
                        :model-value="unit"
                        :legend="t('crop.units')"
                        :aria-label="t('crop.units')"
                        :items="unitOptions"
                        orientation="horizontal"
                        :ui="horizontalRadioGroupUi"
                        @update:model-value="handleUnitUpdate"
                    />

                    <PdfPageScopeRadioGroup
                        v-model:scope="scope"
                        v-model:range-input="rangeInput"
                        :legend="t('crop.applyTo')"
                        :items="scopeOptions"
                        :range-label="t('crop.scopeRange')"
                        :placeholder="t('crop.rangePlaceholder')"
                    />
                </template>
            </div>
        </template>

        <template #footer>
            <UButton
                :class="isCompactViewport ? 'w-full min-h-[var(--app-compact-touch-target)] justify-center whitespace-normal' : undefined"
                color="neutral"
                variant="outline"
                :label="t('crop.removeCrop')"
                :disabled="loading || pageSelectionCount(cropSelection) === 0"
                @click="handleRemoveCrop"
            />
            <div :class="isCompactViewport ? 'w-full' : 'ms-auto flex min-w-0 flex-wrap justify-end gap-2'">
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
                    :label="t('crop.apply')"
                    :disabled="loading || !isValid"
                    @click="handleApply"
                />
            </div>
        </template>
    </UModal>
</template>

<script setup lang="ts">
import { useBackDismissal } from '@app/composables/androidBackStack';
import type { ICropApplyPayload, ICropMargins, ICropRemovePayload, IPageGeometry, TCropUnit } from '@app/types/crop';
import {
    boxToDisplayNormalizedRect,
    marginsToDisplayNormalizedRect,
    normalizeCropRotation,
    pointsToUnit,
    unitStep,
    unitToPoints,
} from '@app/utils/pdfCropCoordinates';
import { parsePageRangeInput } from '@app/modules/document-viewer/public';
import { createRangePageSelection, materializePageSelection, pageSelectionCount } from '@app/utils/pdfPageSelection';
import type { TPageSelection } from '@app/utils/pdfPageSelection';
import PdfPageScopeRadioGroup from '@app/modules/pdf-viewer/components/PdfPageScopeRadioGroup.vue';
import { usePdfPageScopeSelection, type TPdfPageScope } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfPageScopeSelection';

interface ICropMarginField {
    side: Exclude<keyof ICropMargins, 'physical'>;
    label: string;
    modelValue: number;
}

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
    initialMargins,
    loading = false,
    geometry,
    selectedPages,
    selectedPageSelection = undefined,
    totalPages,
} = defineProps<{
    loading?: boolean | undefined;
    totalPages: number;
    currentPage: number;
    selectedPages: number[];
    initialMargins: ICropMargins;
    geometry: IPageGeometry;
    selectedPageSelection?: TPageSelection | null | undefined;
}>();

const emit = defineEmits<{
    apply: [payload: ICropApplyPayload];
    remove: [payload: ICropRemovePayload];
}>();

const { t } = useTypedI18n();

const marginFieldUi = {
    root: 'flex items-center justify-start gap-2',
    wrapper: 'w-14 min-w-0',
    label: 'wrap-anywhere text-sm font-normal',
    container: 'w-24 min-w-0',
} as const;

const horizontalRadioGroupUi = computed(() => ({
    fieldset: 'items-center gap-x-3',
    legend: 'm-0 text-xs text-muted font-normal',
    item: isCompactViewport.value ? 'min-h-[var(--app-compact-touch-target)] items-center' : 'items-center',
    wrapper: 'ms-1',
    label: isCompactViewport.value
        ? 'flex min-h-[var(--app-compact-touch-target)] items-center whitespace-normal font-normal'
        : 'font-normal',
}));

const margins = reactive<ICropMargins>({
    top: 0,
    bottom: 0,
    left: 0,
    right: 0,
});
let marginsDirty = false;

const unit = ref<TCropUnit>('pt');

const currentStep = computed(() => unitStep(unit.value));

const displayTop = computed(() => formatDisplay(margins.top));
const displayBottom = computed(() => formatDisplay(margins.bottom));
const displayLeft = computed(() => formatDisplay(margins.left));
const displayRight = computed(() => formatDisplay(margins.right));

const displayNumberFormatOptions = computed(() => ({ maximumFractionDigits: unit.value === 'in' ? 2 : 1 }));

const marginFields = computed<ICropMarginField[]>(() => [
    {
        side: 'top',
        label: t('crop.marginTop'),
        modelValue: displayTop.value,
    },
    {
        side: 'bottom',
        label: t('crop.marginBottom'),
        modelValue: displayBottom.value,
    },
    {
        side: 'left',
        label: t('crop.marginLeft'),
        modelValue: displayLeft.value,
    },
    {
        side: 'right',
        label: t('crop.marginRight'),
        modelValue: displayRight.value,
    },
]);

const unitOptions = computed<
    Array<{
        value: TCropUnit;
        label: string;
    }>
>(() => [
    {
        value: 'pt',
        label: t('crop.unitPoints'),
    },
    {
        value: 'mm',
        label: t('crop.unitMillimeters'),
    },
    {
        value: 'in',
        label: t('crop.unitInches'),
    },
]);

function isCropUnit(value: unknown): value is TCropUnit {
    return value === 'pt' || value === 'mm' || value === 'in';
}

function handleUnitUpdate(value: unknown) {
    if (isCropUnit(value)) {
        unit.value = value;
    }
}

function resolveRangeSelection() {
    const range = parsePageRangeInput(rangeInput.value, totalPages);
    return range ? createRangePageSelection(totalPages, range.startPage, range.endPage) : null;
}

const { scope, rangeInput, normalizedSelectedPageSelection, resetScopeForOpen, resolveScopedPageSelection } = usePdfPageScopeSelection({
    totalPages: () => totalPages,
    currentPage: () => currentPage,
    selectedPages: () => selectedPages,
    selectedPageSelection: () => selectedPageSelection ?? null,
    resolveRangeSelection,
});

const scopeOptions = computed(() => {
    const options: Array<{
        value: TPdfPageScope;
        label: string;
    }> = [
        {
            value: 'all',
            label: t('crop.scopeAll', { count: totalPages }),
        },
        {
            value: 'current',
            label: t('crop.scopeCurrent', { page: currentPage }),
        },
        {
            value: 'even',
            label: t('crop.scopeEven'),
        },
        {
            value: 'odd',
            label: t('crop.scopeOdd'),
        },
    ];

    const selectedCount = pageSelectionCount(normalizedSelectedPageSelection.value);
    if (selectedCount > 0) {
        options.push({
            value: 'selected',
            label: t('crop.scopeSelected', { count: selectedCount }),
        });
    }

    // Last, so the always-present range field sits directly under it.
    options.push({
        value: 'range',
        label: t('crop.scopeRange'),
    });

    return options;
});

function formatDisplay(pts: number) {
    const value = pointsToUnit(pts, unit.value, geometry.userUnit);
    const precision = unit.value === 'in' ? 2 : 1;
    return parseFloat(value.toFixed(precision));
}

function updateMargin(side: ICropMarginField['side'], displayValue: number | null) {
    const numValue = displayValue ?? Number.NaN;
    if (Number.isFinite(numValue) && numValue >= 0) {
        margins[side] = unitToPoints(numValue, unit.value, geometry.userUnit);
        marginsDirty = true;
    }
}

const previewAreaStyle = computed(() => {
    const rect = marginsToDisplayNormalizedRect(margins, geometry.mediaBox, geometry.rotation);
    return {
        left: `${rect.x * 100}%`,
        top: `${rect.y * 100}%`,
        width: `${rect.width * 100}%`,
        height: `${rect.height * 100}%`,
    };
});

const previewCurrentStyle = computed(() => {
    if (!geometry.cropBox) {
        return null;
    }

    const rect = boxToDisplayNormalizedRect(geometry.cropBox, geometry.mediaBox, geometry.rotation);
    return {
        left: `${rect.x * 100}%`,
        top: `${rect.y * 100}%`,
        width: `${rect.width * 100}%`,
        height: `${rect.height * 100}%`,
    };
});

const previewPageStyle = computed(() => {
    const normalizedRotation = normalizeCropRotation(geometry.rotation);
    const isQuarterTurn = normalizedRotation === 90 || normalizedRotation === 270;
    const width = Math.max(isQuarterTurn ? geometry.mediaBox.height : geometry.mediaBox.width, 1);
    const height = Math.max(isQuarterTurn ? geometry.mediaBox.width : geometry.mediaBox.height, 1);
    return { aspectRatio: `${width} / ${height}` };
});

const isValid = computed(() => {
    const cropWidth = geometry.mediaBox.width - margins.left - margins.right;
    const cropHeight = geometry.mediaBox.height - margins.top - margins.bottom;
    return cropWidth > 0 && cropHeight > 0 && pageSelectionCount(cropSelection.value) > 0;
});

const cropSelection = computed<TPageSelection>(() => {
    return (
        resolveScopedPageSelection() ?? {
            kind: 'none',
            pageCount: totalPages,
        }
    );
});

/** Keep the legacy payload small. Native-aware callers use pageSelection. */
const cropPages = computed((): number[] => {
    const selection = cropSelection.value;
    return pageSelectionCount(selection) <= 100_000 ? materializePageSelection(selection) : [];
});

function syncMarginsFromProps() {
    margins.top = initialMargins.top;
    margins.bottom = initialMargins.bottom;
    margins.left = initialMargins.left;
    margins.right = initialMargins.right;
    marginsDirty = false;
}

function handleApply() {
    if (!isValid.value) {
        return;
    }

    emit('apply', {
        margins: {
            top: margins.top * geometry.userUnit,
            bottom: margins.bottom * geometry.userUnit,
            left: margins.left * geometry.userUnit,
            right: margins.right * geometry.userUnit,
            physical: true,
        },
        pages: cropPages.value,
        pageSelection: cropSelection.value,
    });
    open.value = false;
}

function handleRemoveCrop() {
    const pages = cropPages.value;
    if (pageSelectionCount(cropSelection.value) === 0) {
        return;
    }

    emit('remove', {
        pages,
        pageSelection: cropSelection.value,
    });
    open.value = false;
}

watch(
    () => [open.value, loading, initialMargins.top, initialMargins.bottom, initialMargins.left, initialMargins.right] as const,
    ([isOpen, isLoading, top, bottom, left, right], previous) => {
        if (!previous || isOpen !== previous[0]) {
            if (!isOpen) {
                marginsDirty = false;
                return;
            }
            syncMarginsFromProps();
            resetScopeForOpen('current');
            return;
        }
        if (!isOpen || isLoading) {
            return;
        }
        const loadingCompleted = previous[1];
        const marginsChanged = top !== previous[2] || bottom !== previous[3] || left !== previous[4] || right !== previous[5];
        if (loadingCompleted || (marginsChanged && !marginsDirty)) {
            syncMarginsFromProps();
        }
    },
    { immediate: true },
);
</script>

<style scoped>
.crop-preview-container {
    width: var(--app-crop-dialog-input-width);
    max-width: 100%;
    flex-shrink: 0;
}

.crop-preview-page {
    position: relative;
    width: 100%;
    aspect-ratio: 210 / 297;
    border: 1px solid var(--ui-border);
    border-radius: var(--app-radius-sm);
    background: var(--ui-bg);
    overflow: hidden;
}

.crop-preview-area {
    position: absolute;
    background: var(--ui-primary);
    opacity: 0.15;
    border: 1.5px solid var(--ui-primary);
}

.crop-preview-current {
    position: absolute;
    border: 1px dashed color-mix(in oklab, var(--ui-border) 70%, var(--ui-text-muted) 30%);
    background: color-mix(in oklab, var(--ui-bg-muted) 65%, transparent);
}
</style>
