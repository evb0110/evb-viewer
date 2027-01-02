<template>
    <AppModal
        v-model:open="open"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
        :title="t('toolbar.crop')"
        footer-class="crop-dialog-footer"
    >
        <template #description>
            <span class="app-visually-hidden">
                {{ t('crop.dialogDescription') }}
            </span>
        </template>

        <template #body>
            <form
                :id="formId"
                class="crop-layout"
                @submit.prevent="handleApply"
            >
                <div class="crop-main">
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

                    <div class="crop-margins">
                        <p class="crop-margins-title">
                            {{ t('scanCleanup.margins.title') }}
                        </p>

                        <AppFormField
                            v-for="field in marginFields"
                            :key="field.side"
                            :label="field.label"
                            orientation="horizontal"
                            class="crop-margin-field"
                        >
                            <AppInputNumber
                                :model-value="field.modelValue"
                                :step="currentStep"
                                :min="0"
                                :format-options="displayNumberFormatOptions"
                                :aria-invalid="!hasUsableMargins || undefined"
                                :aria-describedby="hasUsableMargins ? undefined : marginsErrorId"
                                :increment="false"
                                :decrement="false"
                                class="crop-margin-input"
                                @update:model-value="updateMargin(field.side, $event)"
                            />
                        </AppFormField>
                    </div>
                </div>

                <p
                    v-if="!hasUsableMargins"
                    :id="marginsErrorId"
                    role="alert"
                    class="crop-error"
                    >{{ t('crop.invalidMargins') }}</p
                >

                <AppRadioGroup
                    :model-value="unit"
                    :legend="t('crop.units')"
                    :aria-label="t('crop.units')"
                    :items="unitOptions"
                    orientation="horizontal"
                    :compact="isCompactViewport"
                    class="crop-unit-radio"
                    @update:model-value="handleUnitUpdate"
                />

                <PdfPageScopeRadioGroup
                    v-model:scope="scope"
                    v-model:range-input="rangeInput"
                    :legend="t('crop.applyTo')"
                    :items="scopeOptions"
                    :range-label="t('print.scopeRange')"
                    :placeholder="t('crop.rangePlaceholder')"
                    :invalid="rangeInvalid"
                    :described-by="rangeInvalid ? rangeErrorId : undefined"
                    @range-blur="rangeTouched = true"
                />
                <p
                    v-if="rangeInvalid"
                    :id="rangeErrorId"
                    role="alert"
                    class="crop-error"
                >
                    {{ t('crop.invalidRange', { total: totalPages }) }}
                </p>
            </form>
        </template>

        <template #footer>
            <AppButton
                :class="isCompactViewport ? 'app-compact-action' : undefined"
                color="neutral"
                variant="outline"
                :label="t('crop.removeCrop')"
                :disabled="pageSelectionCount(cropSelection) === 0"
                @click="handleRemoveCrop"
            />
            <div :class="['crop-footer-actions', { 'is-compact': isCompactViewport }]">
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
                    :label="t('crop.apply')"
                    :disabled="!isValid"
                />
            </div>
        </template>
    </AppModal>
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
import { parsePageRangeInput } from '@app/modules/document-viewer/public/pageLabels';
import { createRangePageSelection, materializePageSelection, pageSelectionCount } from '@app/utils/pdfPageSelection';
import type { TPageSelection } from '@app/utils/pdfPageSelection';
import PdfPageScopeRadioGroup from '@app/modules/pdf-viewer/components/PdfPageScopeRadioGroup.vue';
import type { TDocumentPageLabelLookup } from '@app/modules/document-viewer/public/pageLabels';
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
    geometry,
    pageLabels = null,
    selectedPages,
    selectedPageSelection = undefined,
    totalPages,
} = defineProps<{
    totalPages: number;
    currentPage: number;
    pageLabels?: TDocumentPageLabelLookup;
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

const {
    scope,
    rangeInput,
    rangeTouched,
    currentPageCaption,
    normalizedSelectedPageSelection,
    resetScopeForOpen,
    resolveScopedPageSelection,
} = usePdfPageScopeSelection({
    totalPages: () => totalPages,
    currentPage: () => currentPage,
    pageLabels: () => pageLabels,
    formatPdfPage: (page) => t('common.pdfPage', { page }),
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
            label: t('print.scopeAll', { count: totalPages }),
        },
        {
            value: 'current',
            label: t('print.scopeCurrent', { page: currentPageCaption.value }),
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
            label: t('print.scopeSelected', { count: selectedCount }),
        });
    }

    // Last, so the always-present range field sits directly under it.
    options.push({
        value: 'range',
        label: t('print.scopeRange'),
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

const formId = useId();
const marginsErrorId = useId();
const rangeErrorId = useId();
const rangeInvalid = computed(() => scope.value === 'range' && rangeTouched.value && resolveRangeSelection() === null);
const hasUsableMargins = computed(() => {
    const cropWidth = geometry.mediaBox.width - margins.left - margins.right;
    const cropHeight = geometry.mediaBox.height - margins.top - margins.bottom;
    return cropWidth > 0 && cropHeight > 0;
});
const isValid = computed(() => hasUsableMargins.value && pageSelectionCount(cropSelection.value) > 0);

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
    if (!open.value || !isValid.value) {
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
    () => [open.value, initialMargins.top, initialMargins.bottom, initialMargins.left, initialMargins.right] as const,
    ([isOpen], previous) => {
        if (!isOpen) {
            marginsDirty = false;
            return;
        }
        if (!previous?.[0]) {
            syncMarginsFromProps();
            resetScopeForOpen('current');
        } else if (!marginsDirty) {
            syncMarginsFromProps();
        }
    },
    { immediate: true },
);
</script>

<style scoped>
:global(.crop-dialog-footer) {
    justify-content: space-between;
}

.crop-layout {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-12xl);
    container-type: inline-size;
}

.crop-main {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-12xl);
}

@container (width >= 20rem) {
    .crop-main {
        flex-direction: row;
    }
}

.crop-margins {
    display: flex;
    flex: 1;
    flex-direction: column;
    gap: var(--app-space-3xl);
    min-width: 0;
}

.crop-margins-title {
    margin: 0 0 var(--app-space-3xs);
    color: var(--app-text-highlighted);
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-semibold);
    line-height: var(--app-line-height-text);
}

.crop-error {
    margin: 0;
    color: var(--app-error);
    font-size: var(--app-text-size-body-sm);
}

.crop-layout > .page-scope {
    padding-block-start: var(--app-space-12xl);
    border-block-start: var(--app-hairline-height) solid var(--app-border);
}

.crop-margin-field {
    display: flex;
    align-items: center;
    justify-content: flex-start;
    gap: var(--app-space-3xl);
}

.crop-margin-field {
    --app-form-field-wrapper-width: var(--app-crop-margin-label-width);
    --app-form-field-label-size: var(--app-font-size-sm);
    --app-form-field-label-weight: 400;
    --app-form-field-label-line-height: var(--app-line-height-sm);
    --app-form-field-label-overflow-wrap: anywhere;
    --app-form-field-container-width: var(--app-crop-margin-input-width);
}

.crop-margin-input {
    width: 100%;
}

.crop-unit-radio {
    --app-radio-fieldset-align: center;
    --app-radio-fieldset-gap: var(--app-space-sm) var(--app-space-9xl);
    --app-radio-legend-margin: 0;
    --app-radio-legend-color: var(--app-text-highlighted);
    --app-radio-legend-size: var(--app-text-size-body);
    --app-radio-legend-weight: var(--app-font-weight-semibold);
    --app-radio-legend-line-height: var(--app-line-height-xs);
    --app-radio-item-align: center;
    --app-radio-wrapper-margin-start: var(--app-space-sm);
    --app-radio-label-weight: 400;
}

.crop-footer-actions {
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: var(--app-space-3xl);
    min-width: 0;
    margin-inline-start: auto;
}

.crop-footer-actions.is-compact {
    display: block;
    width: 100%;
    margin-inline-start: 0;
}

.crop-preview-container {
    width: var(--app-crop-dialog-input-width);
    max-width: 100%;
    flex-shrink: 0;
}

.crop-preview-page {
    position: relative;
    width: 100%;
    aspect-ratio: 210 / 297;
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-sm);
    background: var(--app-bg);
    overflow: hidden;
}

.crop-preview-area {
    position: absolute;
    background: var(--app-accent-soft-bg);
    border: var(--app-drop-indicator-height) solid var(--app-primary);
}

.crop-preview-current {
    position: absolute;
    border: 1px dashed color-mix(in oklab, var(--app-border) 70%, var(--app-text-muted) 30%);
    background: color-mix(in oklab, var(--app-bg-muted) 65%, transparent);
}
</style>
