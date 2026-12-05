<template>
    <UModal
        v-if="workingCopyPath"
        v-model:open="isOpen"
        :title="t('ocr.runTitle')"
        :dismissible="!progress.isRunning && !isExporting"
        :ui="ocrModalUi"
    >
        <template #description>
            <span class="sr-only">
                {{ t('ocr.dialogDescription') }}
            </span>
        </template>

        <AppTooltip
            v-if="!hideTrigger"
            :text="triggerTooltip"
            :delay-duration="1200"
        >
            <UButton
                :class="[
                    'ocr-trigger',
                    {
                        'is-active': isOpen || progress.isRunning,
                    },
                ]"
                :disabled="disabled && !progress.isRunning"
                color="neutral"
                variant="ghost"
                size="md"
                square
                :icon="triggerButtonIcon"
                :aria-label="triggerTooltip"
                :aria-pressed="isOpen || progress.isRunning"
                type="button"
                :ui="{leadingIcon: progress.isRunning ? 'size-5 animate-spin motion-reduce:animate-none' : 'size-5'}"
            />
        </AppTooltip>
        <span
            v-else
            class="hidden-trigger"
            aria-hidden="true"
        />

        <template #body>
            <div
                ref="ocrBodyRef"
                class="ocr-body flex min-h-0 flex-1 flex-col gap-4"
                :class="{'is-configuring': isConfiguring}"
                :style="searchFrameStyle"
            >
                <!-- Configuration stays editable after an OCR error so errors remain recoverable -->
                <template v-if="isConfiguring">
                    <div class="ocr-settings app-scrollbar app-scroll-region--balanced flex flex-col gap-4">
                        <div
                            v-if="viewState === 'error'"
                            class="error"
                            role="alert"
                            aria-live="assertive"
                        >
                            <UIcon
                                name="i-ph-warning-circle"
                                class="size-4"
                            />
                            <div class="error-content flex flex-1 flex-col gap-2">
                                <span class="error-text">{{ effectiveError }}</span>
                                <span
                                    v-if="hasLanguageDownloadFailure"
                                    class="error-retry-hint"
                                >
                                    {{ t('ocr.languagePicker.retryDownload') }}
                                </span>
                                <AppTooltip
                                    :text="copyLogsTooltip"
                                    :delay-duration="1200"
                                >
                                    <UButton
                                        icon="i-ph-copy"
                                        variant="ghost"
                                        color="neutral"
                                        size="xs"
                                        class="copy-logs"
                                        :loading="isCopyingLogs"
                                        :ui="{leadingIcon: 'motion-reduce:animate-none'}"
                                        :aria-label="t('ocr.copyLogs')"
                                        @click="handleCopyLogs"
                                    />
                                </AppTooltip>
                            </div>
                        </div>

                        <div class="section">
                            <URadioGroup
                                v-model="pageRangeModel"
                                name="pageRange"
                                :legend="t('ocr.pages')"
                                :items="pageRangeOptions"
                                value-key="value"
                                variant="table"
                                orientation="horizontal"
                                indicator="hidden"
                                :ui="segmentedRadioGroupUi"
                            />
                            <div
                                class="custom-range-reveal"
                                :class="{'is-open': showCustomRange}"
                            >
                                <div class="custom-range-reveal-inner">
                                    <UInput
                                        v-model="customRangeModel"
                                        :placeholder="t('ocr.customRangePlaceholder')"
                                        size="sm"
                                        class="custom-input"
                                        :disabled="!showCustomRange"
                                        :tabindex="showCustomRange ? 0 : -1"
                                        :aria-hidden="!showCustomRange"
                                    />
                                </div>
                            </div>
                        </div>

                        <div class="section">
                            <URadioGroup
                                v-model="supersessionChoiceModel"
                                name="ocrSupersessionPolicy"
                                :items="supersessionChoiceItems"
                                value-key="value"
                                :ui="listRadioGroupUi"
                            >
                                <template #legend>
                                    {{ t('ocr.supersession.label') }}
                                    <OcrSettingHelpTooltip
                                        :trigger-label="t('ocr.settingHelpAria', {setting: t('ocr.supersession.label')})"
                                        :options="supersessionPolicyHelpItems"
                                    />
                                </template>
                                <template #description="{item}">
                                    <span class="policy-option-description">{{ item.description }}</span>
                                </template>
                            </URadioGroup>
                            <UCollapsible
                                v-if="supersessionChoiceModel === 'repeat'"
                                v-model:open="repeatAdvancedOpen"
                                :unmount-on-hide="false"
                                class="supersession-advanced"
                            >
                                <template #default="{open: isAdvancedOpen}">
                                    <button
                                        type="button"
                                        class="supersession-advanced-toggle"
                                        :aria-expanded="isAdvancedOpen ? 'true' : 'false'"
                                    >
                                        <UIcon
                                            :name="isAdvancedOpen ? 'i-ph-caret-down' : 'i-ph-caret-right'"
                                            class="supersession-advanced-icon"
                                        />
                                        <span>{{ t('ocr.supersession.advanced') }}</span>
                                    </button>
                                </template>
                                <template #content>
                                    <div class="supersession-advanced-content">
                                        <UCheckbox
                                            v-model="replaceOnlyEvbModel"
                                            :label="t('ocr.supersession.onlyEvb')"
                                        />
                                    </div>
                                </template>
                            </UCollapsible>
                        </div>

                        <div class="section">
                            <URadioGroup
                                v-model="qualityProfileModel"
                                name="ocrQualityProfile"
                                :legend="t('ocr.qualityProfile.label')"
                                :items="qualityProfileItems"
                                value-key="value"
                                variant="table"
                                orientation="horizontal"
                                indicator="hidden"
                                :ui="segmentedRadioGroupUi"
                            >
                                <template #legend>
                                    {{ t('ocr.qualityProfile.label') }}
                                    <OcrSettingHelpTooltip
                                        :trigger-label="t('ocr.settingHelpAria', {setting: t('ocr.qualityProfile.label')})"
                                        :options="qualityProfileHelpItems"
                                    />
                                </template>
                            </URadioGroup>
                        </div>

                        <div class="section-row">
                            <div class="section">
                                <URadioGroup
                                    v-model="preprocessingModeModel"
                                    name="ocrPreprocessingMode"
                                    :legend="t('ocr.preprocessing.label')"
                                    :items="preprocessingModeItems"
                                    value-key="value"
                                    variant="table"
                                    orientation="horizontal"
                                    indicator="hidden"
                                    :ui="segmentedRadioGroupUi"
                                >
                                    <template #legend>
                                        {{ t('ocr.preprocessing.label') }}
                                        <OcrSettingHelpTooltip
                                            :trigger-label="t('ocr.settingHelpAria', {setting: t('ocr.preprocessing.label')})"
                                            :options="preprocessingModeHelpItems"
                                        />
                                    </template>
                                </URadioGroup>
                            </div>

                            <div class="section">
                                <UFormField
                                    :label="t('ocr.pageSegmentation.label')"
                                    :ui="formFieldUi"
                                >
                                    <template #label>
                                        {{ t('ocr.pageSegmentation.label') }}
                                        <OcrSettingHelpTooltip
                                            :trigger-label="t('ocr.settingHelpAria', {setting: t('ocr.pageSegmentation.label')})"
                                            :options="pageSegmentationHelpItems"
                                        />
                                    </template>
                                    <USelect
                                        id="ocr-page-segmentation-mode"
                                        v-model="pageSegmentationModeSelectValue"
                                        :items="pageSegmentationItems"
                                        value-key="value"
                                        class="w-full"
                                        size="sm"
                                    />
                                </UFormField>
                            </div>
                        </div>
                    </div>
                    <div class="section language-picker">
                        <div class="language-picker-header">
                            <div class="language-picker-heading">
                                <span class="label">{{ t('ocr.languages') }}</span>
                                <span class="language-selection-count">
                                    {{
                                        t('ocr.languagePicker.selectionCount', {
                                            selected: selectedLanguagesModel.length,
                                            max: maxLanguagesPerPage,
                                        })
                                    }}
                                </span>
                            </div>
                            <AppSearchInput
                                v-if="showLanguageSearch"
                                v-model="languageSearchQueryModel"
                                icon="i-ph-magnifying-glass"
                                :placeholder="t('ocr.languagePicker.searchPlaceholder')"
                                :aria-label="t('ocr.languagePicker.searchPlaceholder')"
                                size="sm"
                                class="language-search"
                            />
                        </div>
                        <p
                            v-if="hasMultipleSelectedLanguages"
                            class="language-multilingual-note"
                            role="note"
                        >
                            <UIcon
                                name="i-ph-info"
                                class="language-multilingual-note-icon size-3.5"
                                aria-hidden="true"
                            />
                            <span>{{ t('ocr.languagePicker.multiLanguageNote') }}</span>
                        </p>
                        <div
                            ref="languagePickerListRef"
                            class="language-picker-list app-scrollbar app-scroll-region--balanced"
                        >
                            <p
                                v-if="languageInventoryState === 'loading'"
                                class="language-inventory-status"
                                role="status"
                                aria-live="polite"
                            >
                                {{ t('ocr.languagePicker.inventoryLoading') }}
                            </p>
                            <p
                                v-else-if="languageInventoryState === 'unavailable'"
                                class="language-inventory-status"
                                role="alert"
                            >
                                {{ t('ocr.languagePicker.inventoryUnavailable') }}
                            </p>
                            <template v-else-if="languagePickerItems.length > 0">
                                <template
                                    v-for="group in visibleLanguagePickerGroups"
                                    :key="group.key"
                                >
                                    <p class="language-group-heading">
                                        {{ group.legend }}
                                    </p>
                                    <div
                                        role="group"
                                        :aria-label="group.legend"
                                        class="language-chip-group"
                                    >
                                        <div
                                            v-for="item in group.items"
                                            :key="item.value"
                                            data-slot="item"
                                            :data-language-code="item.value"
                                            :data-primary="item.isPrimary ? 'true' : undefined"
                                            :class="[
                                                'language-chip',
                                                {
                                                    'is-selected': item.isSelected,
                                                    'is-primary': item.isPrimary,
                                                    'is-disabled': item.isDisabled,
                                                },
                                            ]"
                                        >
                                            <button
                                                type="button"
                                                role="checkbox"
                                                class="language-chip-toggle"
                                                :aria-checked="item.isSelected ? 'true' : 'false'"
                                                :aria-disabled="item.isDisabled || item.isLastSelected ? 'true' : undefined"
                                                :disabled="item.isDisabled"
                                                @click="handleToggleLanguageChip(item.value)"
                                            >
                                                <span class="chip-name">{{ item.label }}</span>
                                                <span
                                                    class="chip-code"
                                                    :class="{'is-selected': item.isSelected}"
                                                    >{{ item.value }}</span
                                                >
                                                <span
                                                    v-if="item.isPrimary"
                                                    class="chip-primary-badge"
                                                >
                                                    {{ t('ocr.languagePicker.primaryBadge') }}
                                                </span>
                                                <span
                                                    v-if="item.modelState !== 'ready'"
                                                    class="chip-state"
                                                    :class="{'is-error': item.modelState === 'error'}"
                                                >
                                                    <UIcon
                                                        :name="getLanguageModelStateIcon(item.modelState)"
                                                        class="size-3 motion-reduce:animate-none"
                                                        :class="{'animate-spin': item.modelState === 'downloading'}"
                                                        aria-hidden="true"
                                                    />
                                                    {{ t(getLanguageModelStateLabelKey(item.modelState), undefined) }}
                                                </span>
                                            </button>
                                            <button
                                                v-if="item.isSelected && !item.isPrimary"
                                                type="button"
                                                class="chip-promote-button"
                                                :aria-label="t('ocr.languagePicker.makePrimaryAria', {language: item.label})"
                                                @click="handlePromotePrimaryLanguage(item.value)"
                                            >
                                                <UIcon
                                                    name="i-ph-arrow-up"
                                                    class="size-3 shrink-0"
                                                    aria-hidden="true"
                                                />
                                                <span>{{ t('ocr.languagePicker.makePrimary') }}</span>
                                            </button>
                                        </div>
                                    </div>
                                </template>
                            </template>
                            <p
                                v-else
                                class="language-empty"
                            >
                                {{ t('ocr.languagePicker.noResults') }}
                            </p>
                        </div>
                    </div>
                </template>

                <div
                    v-else-if="viewState === 'running' || viewState === 'applying'"
                    class="ocr-progress-panel flex flex-col gap-3"
                    role="status"
                    aria-live="polite"
                >
                    <AppProgressBar :value="progressPercent" />
                    <span class="progress-text">{{ viewState === 'applying' ? applyingStatusText : progressStatusText }}</span>
                    <span
                        v-if="progress.status === 'cancel-requested' && effectiveError"
                        class="progress-error"
                        role="alert"
                        aria-live="assertive"
                    >
                        {{ effectiveError }}
                    </span>
                </div>

                <div
                    v-else
                    class="ocr-results-panel flex flex-col items-center gap-3"
                    role="status"
                    aria-live="polite"
                >
                    <UIcon
                        :name="hasResultWarning ? 'i-ph-warning-circle' : 'i-ph-check-circle'"
                        :class="['results-icon size-8', {'is-warning': hasResultWarning}]"
                    />
                    <span class="results-text">{{ resultStatusText }}</span>
                    <div
                        v-if="hasResultWarning"
                        class="results-warning"
                        role="alert"
                        aria-live="assertive"
                    >
                        <p class="results-warning-text app-scrollbar">{{ effectiveError }}</p>
                        <AppTooltip
                            :text="copyLogsTooltip"
                            :delay-duration="1200"
                        >
                            <UButton
                                icon="i-ph-copy"
                                variant="ghost"
                                color="neutral"
                                size="xs"
                                class="copy-logs"
                                :loading="isCopyingLogs"
                                :ui="{leadingIcon: 'motion-reduce:animate-none'}"
                                :aria-label="t('ocr.copyLogs')"
                                @click="handleCopyLogs"
                            />
                        </AppTooltip>
                    </div>
                </div>
            </div>
        </template>

        <template #footer>
            <template v-if="viewState === 'running' || viewState === 'applying'">
                <UButton
                    v-if="viewState === 'running'"
                    color="neutral"
                    variant="outline"
                    icon="i-ph-x"
                    :label="t('ocr.cancel')"
                    :disabled="progress.status === 'cancel-requested' && !effectiveError"
                    @click="handleCancel"
                />
            </template>
            <template v-else-if="viewState === 'results'">
                <UButton
                    v-if="isExporting"
                    color="neutral"
                    variant="outline"
                    icon="i-ph-x"
                    :label="t('ocr.cancel')"
                    @click="handleCancelDocxExport"
                />
                <UButton
                    color="neutral"
                    variant="outline"
                    :label="t('common.close')"
                    :disabled="isExporting"
                    @click="isOpen = false"
                />
                <UButton
                    color="primary"
                    icon="i-ph-file-text"
                    :label="t('ocr.exportDocx')"
                    :loading="isExporting"
                    :ui="{leadingIcon: 'motion-reduce:animate-none'}"
                    :disabled="isExporting || !workingCopyPath"
                    @click="handleExportDocx"
                />
            </template>
            <template v-else>
                <UButton
                    color="neutral"
                    variant="outline"
                    :label="t('common.cancel')"
                    @click="isOpen = false"
                />
                <UButton
                    color="primary"
                    icon="i-ph-play"
                    :label="
                        hasSelectedLanguageDownload
                            ? t('ocr.languagePicker.downloadAndStart')
                            : t('ocr.languagePicker.startWithoutDownload')
                    "
                    :disabled="!canRunOcr"
                    @click="handleRunOcr"
                />
            </template>
        </template>
    </UModal>
</template>

<script setup lang="ts">
import type {TDocumentRef} from '@contracts/documentRef';
import type {TOcrPreprocessingMode, TOcrQualityProfile} from '@contracts/electronApiOcr';
import type {TOcrLanguageCode} from '@contracts/ocrLanguages';
import type {TTranslationKey} from '@i18n-app';
import AppProgressBar from '@app/components/AppProgressBar.vue';
import OcrSettingHelpTooltip from '@app/modules/ocr-panel/components/OcrSettingHelpTooltip.vue';
import {OCR_PAGE_SEGMENTATION_AUTOMATIC_VALUE} from '@app/modules/ocr-panel/runtime/ocrPopupSettings';
import type {TOcrLanguageModelDisplayState, TOcrPopupPresenter} from '@app/modules/ocr-panel/runtime/useOcrPopupPresenter';
import {getReaderCommandToolbarIcon} from '@app/utils/readerCommandIcons';
import type {TOcrPageRange} from '@app/utils/ocr/ocrTypes';
import AppSearchInput from '@app/components/AppSearchInput.vue';
import {useWindowSize} from '@vueuse/core';

const {t} = useTypedI18n();
type TOcrQualityProfileLabelKey = Extract<TTranslationKey, `ocr.qualityProfile.options.${string}`>;
type TOcrPreprocessingModeLabelKey = Extract<TTranslationKey, `ocr.preprocessing.options.${string}`>;
type TOcrPageSegmentationLabelKey = Extract<TTranslationKey, `ocr.pageSegmentation.options.${string}`>;
type TOcrQualityProfileHelpKey = Extract<TTranslationKey, `ocr.qualityProfile.help.${string}`>;
type TOcrPreprocessingModeHelpKey = Extract<TTranslationKey, `ocr.preprocessing.help.${string}`>;
type TOcrPageSegmentationHelpKey = Extract<TTranslationKey, `ocr.pageSegmentation.help.${string}`>;
type TOcrSupersessionChoice = 'missing-only' | 'repeat';
type TOcrSupersessionChoiceLabelKey = Extract<TTranslationKey, `ocr.supersession.primaryOptions.${string}`>;
type TOcrSupersessionChoiceDescriptionKey = Extract<TTranslationKey, `ocr.supersession.primaryDescriptions.${string}`>;
type TOcrLanguageModelStateLabelKey = Extract<TTranslationKey, `ocr.languageModelState.${string}`>;

const ocrQualityProfileOptions = ['balanced', 'accurate', 'poor-scan'] as const satisfies readonly TOcrQualityProfile[];

const ocrPreprocessingModeOptions = ['off', 'clean'] as const satisfies readonly TOcrPreprocessingMode[];

const ocrSupersessionChoices = ['repeat', 'missing-only'] as const satisfies readonly TOcrSupersessionChoice[];

const ocrPageSegmentationOptions = [
    {
        value: '',
        labelKey: 'ocr.pageSegmentation.options.auto',
        helpKey: 'ocr.pageSegmentation.help.auto',
    },
    {
        value: '6',
        labelKey: 'ocr.pageSegmentation.options.singleBlock',
        helpKey: 'ocr.pageSegmentation.help.singleBlock',
    },
    {
        value: '11',
        labelKey: 'ocr.pageSegmentation.options.sparseText',
        helpKey: 'ocr.pageSegmentation.help.sparseText',
    },
] as const satisfies ReadonlyArray<{
    value: string;
    labelKey: TOcrPageSegmentationLabelKey;
    helpKey: TOcrPageSegmentationHelpKey;
}>;
const formFieldUi = {label: 'label ocr-setting-legend'} as const;
const listRadioGroupUi = {
    fieldset: 'gap-y-2',
    legend: 'label ocr-setting-legend',
    item: 'items-start',
    container: 'mt-0.5',
    label: 'font-normal',
} as const;
const segmentedRadioGroupUi = {
    fieldset: 'w-full gap-x-1',
    legend: 'label ocr-setting-legend',
    item: 'flex-1 cursor-pointer items-center justify-center px-2 py-1.5',
    label: 'w-full truncate text-center text-xs font-medium',
} as const;

interface IProps {
    /** The document's OCR run: it outlives this popup and the view showing it. */
    presenter: TOcrPopupPresenter;
    currentPage: number;
    totalPages: number;
    workingCopyPath: TDocumentRef | null;
    open: boolean;
    isExportingDocx?: boolean;
    externalError?: string | null;
    disabled?: boolean;
    hideTrigger?: boolean;
}

const {
    currentPage,
    disabled = false,
    externalError = undefined,
    hideTrigger = false,
    isExportingDocx,
    open,
    presenter,
    totalPages,
    workingCopyPath,
} = defineProps<IProps>();

const emit = defineEmits<{
    'update:open': [value: boolean];
    'export-docx': [selectedLanguages: string[]];
    'cancel-docx-export': [];
}>();

const isExporting = computed(() => isExportingDocx);
// The run, its progress and its results are the document's. Whether this
// view's dialog is open, and what only this view knows, stay here.
const {
    progress,
    progressPercent,
    showCustomRange,
    isCopyingLogs,
    copyLogsTooltip,
    showSuccessState,
    progressStatusText,
    applyingStatusText,
    triggerTooltip,
    languageSearchQueryModel,
    languageSearchFrame,
    languagePickerItems,
    languagePickerGroups,
    languageInventoryState,
    hasMultipleSelectedLanguages,
    maxLanguagesPerPage,
    hasSelectedLanguageDownload,
    showLanguageSearch,
    hasLanguageDownloadFailure,
    pageRangeModel,
    customRangeModel,
    preprocessingModeModel,
    supersessionChoiceModel,
    replaceOnlyEvbModel,
    selectedLanguagesModel,
    toggleLanguageSelection,
    promotePrimaryLanguage,
    pageSegmentationModeSelectValue,
    qualityProfileModel,
    handleCopyLogs,
    handleRunOcr,
    handleCancel,
    getExportLanguages,
    viewState,
    effectiveError,
    canRunOcr,
    hasResultWarning,
    resultStatusText,
    isOpen,
} = presenter.createViewState({
    disabled: () => disabled,
    externalError: () => externalError,
    open: () => open,
    setOpen: (value) => emit('update:open', value),
});

function handleExportDocx() {
    emit('export-docx', getExportLanguages());
}

function handleCancelDocxExport() {
    emit('cancel-docx-export');
}

const isConfiguring = computed(() => viewState.value === 'configure' || viewState.value === 'error');
const ocrModalUi = computed(() => ({
    content: isConfiguring.value ? 'ocr-dialog-content is-configuring' : 'ocr-dialog-content',
    body: 'ocr-dialog-body',
    footer: 'ocr-dialog-footer',
}));

// The dialog grows with its content, so filtering languages would shrink it
// under the pointer. For as long as a query stays (the document keeps both
// across closing the dialog and switching tabs) the body keeps the height the
// full list gave it; the watcher runs before the filtered list renders. A
// shorter window takes its loss out of that height, so the held frame never
// passes the window cap.
const ocrBodyRef = useTemplateRef<HTMLElement>('ocrBodyRef');
const {height: windowHeight} = useWindowSize();
watch(
    () => languageSearchQueryModel.value.trim() !== '',
    (isSearching) => {
        const bodyHeight = ocrBodyRef.value?.offsetHeight;
        languageSearchFrame.value = isSearching && bodyHeight ? {bodyHeight, windowHeight: windowHeight.value} : null;
    },
);
const searchFrameStyle = computed(() => {
    const frame = languageSearchFrame.value;
    if (!isConfiguring.value || frame === null) {
        return undefined;
    }
    return {minHeight: `${frame.bodyHeight - Math.max(0, frame.windowHeight - windowHeight.value)}px`};
});

const repeatAdvancedOpen = ref(false);
const languagePickerListRef = useTemplateRef<HTMLElement>('languagePickerListRef');

async function focusLanguageChipToggle(code: TOcrLanguageCode) {
    await nextTick();
    languagePickerListRef.value?.querySelector<HTMLButtonElement>(`[data-language-code="${code}"] .language-chip-toggle`)?.focus();
}

function handleToggleLanguageChip(code: TOcrLanguageCode) {
    toggleLanguageSelection(code);
    void focusLanguageChipToggle(code);
}

function handlePromotePrimaryLanguage(code: TOcrLanguageCode) {
    promotePrimaryLanguage(code);
    void focusLanguageChipToggle(code);
}

const visibleLanguagePickerGroups = computed(() =>
    languagePickerGroups.value
        .filter((group) => group.items.length > 0)
        .map((group) => ({
            key: group.key,
            legend: t(`ocr.languagePicker.groups.${group.key}`, undefined),
            items: group.items,
        })),
);

const triggerIcon = computed(() => (showSuccessState.value ? 'ph:check-circle' : getReaderCommandToolbarIcon('ocr')));
const triggerButtonIcon = computed(() => (progress.value.isRunning ? 'ph:circle-notch' : triggerIcon.value));
const pageRangeOptions = computed<
    Array<{
        value: TOcrPageRange;
        label: string;
    }>
>(() => [
    {
        value: 'all',
        label: t('ocr.allPages', {total: totalPages}),
    },
    {
        value: 'current',
        label: t('ocr.currentPage', {page: currentPage}),
    },
    {
        value: 'custom',
        label: t('ocr.customRange'),
    },
]);
const qualityProfileItems = computed<
    Array<{
        value: TOcrQualityProfile;
        label: string;
    }>
>(() =>
    ocrQualityProfileOptions.map((profile) => ({
        value: profile,
        label: t(getQualityProfileLabelKey(profile), undefined),
    })),
);
const preprocessingModeItems = computed<
    Array<{
        value: TOcrPreprocessingMode;
        label: string;
    }>
>(() =>
    ocrPreprocessingModeOptions.map((mode) => ({
        value: mode,
        label: t(getPreprocessingModeLabelKey(mode), undefined),
    })),
);
const supersessionChoiceItems = computed<
    Array<{
        value: TOcrSupersessionChoice;
        label: string;
        description: string;
    }>
>(() =>
    ocrSupersessionChoices.map((choice) => ({
        value: choice,
        label: t(getSupersessionChoiceLabelKey(choice), undefined),
        description: t(getSupersessionChoiceDescriptionKey(choice), undefined),
    })),
);
const supersessionPolicyHelpItems = computed(() =>
    ocrSupersessionChoices.map((choice) => ({
        label: t(getSupersessionChoiceLabelKey(choice), undefined),
        description: t(getSupersessionChoiceDescriptionKey(choice), undefined),
    })),
);
const pageSegmentationItems = computed<
    Array<{
        value: string;
        label: string;
    }>
>(() =>
    ocrPageSegmentationOptions.map((option) => ({
        value: option.value === '' ? OCR_PAGE_SEGMENTATION_AUTOMATIC_VALUE : option.value,
        label: t(option.labelKey, undefined),
    })),
);
const qualityProfileHelpItems = computed(() =>
    ocrQualityProfileOptions.map((profile) => ({
        label: t(getQualityProfileLabelKey(profile), undefined),
        description: t(getQualityProfileHelpKey(profile), undefined),
    })),
);
const preprocessingModeHelpItems = computed(() =>
    ocrPreprocessingModeOptions.map((mode) => ({
        label: t(getPreprocessingModeLabelKey(mode), undefined),
        description: t(getPreprocessingModeHelpKey(mode), undefined),
    })),
);
const pageSegmentationHelpItems = computed(() =>
    ocrPageSegmentationOptions.map((option) => ({
        label: t(option.labelKey, undefined),
        description: t(option.helpKey, undefined),
    })),
);
function getQualityProfileLabelKey(profile: TOcrQualityProfile): TOcrQualityProfileLabelKey {
    return `ocr.qualityProfile.options.${profile}`;
}

function getQualityProfileHelpKey(profile: TOcrQualityProfile): TOcrQualityProfileHelpKey {
    return `ocr.qualityProfile.help.${profile}`;
}

function getPreprocessingModeLabelKey(mode: TOcrPreprocessingMode): TOcrPreprocessingModeLabelKey {
    return `ocr.preprocessing.options.${mode}`;
}

function getPreprocessingModeHelpKey(mode: TOcrPreprocessingMode): TOcrPreprocessingModeHelpKey {
    return `ocr.preprocessing.help.${mode}`;
}

function getSupersessionChoiceLabelKey(choice: TOcrSupersessionChoice): TOcrSupersessionChoiceLabelKey {
    return `ocr.supersession.primaryOptions.${choice}`;
}

function getSupersessionChoiceDescriptionKey(choice: TOcrSupersessionChoice): TOcrSupersessionChoiceDescriptionKey {
    return `ocr.supersession.primaryDescriptions.${choice}`;
}

function getLanguageModelStateLabelKey(state: string): TOcrLanguageModelStateLabelKey {
    const normalizedState: TOcrLanguageModelDisplayState =
        state === 'ready' || state === 'missing' || state === 'downloading' || state === 'error' || state === 'unavailable'
            ? state
            : 'unavailable';
    return `ocr.languageModelState.${normalizedState}`;
}

function getLanguageModelStateIcon(state: string) {
    if (state === 'ready') {
        return 'i-ph-check-circle';
    }
    if (state === 'missing') {
        return 'i-ph-download-simple';
    }
    if (state === 'downloading') {
        return 'i-ph-circle-notch';
    }
    if (state === 'error') {
        return 'i-ph-warning-circle';
    }
    return 'i-ph-question';
}
</script>

<style lang="scss">
/* The dialog takes its content's height up to the window. Progress and
   results get a status-sized frame; the settings get the wide one, at least
   as tall as the settings column, and the language list fills the rest of
   the window before it scrolls. */
.ocr-dialog-content {
    container: ocr-dialog / inline-size;
    width: calc(100vw - var(--app-ocr-dialog-gutter-x));
    max-width: var(--app-content-width-md);
    max-height: calc(100dvh - var(--app-ocr-dialog-gutter-y));
    top: var(--app-ocr-dialog-top);
    translate: -50% 0;
}

.ocr-dialog-content.is-configuring {
    max-width: var(--app-ocr-dialog-max-width);
    min-height: min(var(--app-ocr-dialog-min-height), calc(100dvh - var(--app-ocr-dialog-gutter-y)));
}

.ocr-dialog-body {
    min-height: 0;
    display: flex;
    flex-direction: column;
}

@container ocr-dialog (min-width: 60rem) {
    .ocr-dialog-body {
        overflow-y: hidden;
    }
}

.ocr-dialog-footer {
    justify-content: flex-end;
    gap: var(--app-space-3xl);
}
</style>

<style lang="scss" scoped>
.hidden-trigger {
    display: none;
}

.ocr-trigger {
    width: var(--toolbar-control-height, var(--app-toolbar-control-size));
    height: var(--toolbar-control-height, var(--app-toolbar-control-size));
}

.ocr-trigger.is-active {
    background: var(--app-toolbar-control-active-bg);
    border-color: var(--app-toolbar-control-active-border);
    color: var(--app-toolbar-control-hover-fg);
}

.ocr-trigger:disabled {
    color: var(--app-toolbar-control-disabled-fg);
    opacity: var(--app-toolbar-control-disabled-opacity);
}

.label,
:deep(.label) {
    font-size: var(--app-text-size-micro);
    color: var(--ui-text-muted);
    margin-bottom: var(--app-space-3xl);
    text-transform: uppercase;
    letter-spacing: 0.05em;
}

:deep(.ocr-setting-legend) {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
}

.custom-range-reveal {
    display: grid;
    grid-template-rows: 0fr;
    transition: grid-template-rows 0.18s ease;
}

.custom-range-reveal.is-open {
    grid-template-rows: 1fr;
    padding-top: var(--app-space-3xl);
}

.custom-range-reveal-inner {
    overflow: hidden;
    min-height: 0;
}

.custom-input {
    width: 100%;
}

.policy-option-description {
    display: block;
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-text);
}

.supersession-advanced {
    margin-top: var(--app-space-3xl);
}

.supersession-advanced-toggle {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-sm);
    padding: var(--app-space-2xs) 0;
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-kicker);
}

.supersession-advanced-toggle:focus-visible {
    outline: 2px solid var(--ui-primary);
    outline-offset: 2px;
}

.supersession-advanced-icon {
    color: var(--ui-text-dimmed);
}

.supersession-advanced-content {
    padding: var(--app-space-sm) 0 0 var(--app-space-6xl);
}

.section-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: var(--app-space-12xl);
    align-items: start;
}

/* The heading keeps one line; the search takes the column's width below it. */
.language-picker-header {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    margin-bottom: var(--app-space-3xl);
}

.language-picker-heading {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-3xl);
}

.language-picker-heading .label {
    margin-bottom: 0;
}

.language-selection-count {
    color: var(--ui-text-dimmed);
    font-size: var(--app-text-size-micro);
    font-variant-numeric: tabular-nums;
}

.language-multilingual-note {
    display: flex;
    align-items: flex-start;
    gap: var(--app-space-sm);
    margin: 0 0 var(--app-space-3xl);
    padding: var(--app-space-md) var(--app-space-3xl);
    border: var(--app-hairline-height) solid var(--ui-border);
    border-radius: var(--app-radius-md);
    background: var(--ui-bg-elevated);
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-text);
}

.language-multilingual-note-icon {
    flex: none;
    margin-top: var(--app-space-3xs);
    color: var(--ui-primary);
}

.language-search {
    width: 100%;
}

/* Keep scrolling on this wrapper rather than the checkbox group's <fieldset>:
   a fieldset ignores wheel input over gaps; the wide list fills the fixed frame
   while inventory loads, errors, or search results change. */
.language-picker-list {
    padding: var(--app-space-3xs);
}

@container ocr-dialog (min-width: 60rem) {
    .language-picker {
        min-height: 0;
    }

    .ocr-body.is-configuring {
        display: grid;
        grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    }

    .ocr-settings {
        overflow-y: auto;
        overscroll-behavior: contain;
    }

    .language-picker {
        display: flex;
        flex-direction: column;
    }

    .language-picker-list {
        flex: 1;
        min-height: 0;
        overflow-y: auto;
        overscroll-behavior: contain;
    }
}

.language-inventory-status {
    display: flex;
    align-items: center;
    justify-content: center;
    height: 100%;
    padding: var(--app-space-6xl);
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-kicker);
    text-align: center;
}

.language-group-heading {
    margin: var(--app-space-6xl) var(--app-space-2xs) var(--app-space-sm);
    color: var(--ui-text-dimmed);
    font-size: var(--app-text-size-micro);
    font-weight: var(--app-font-weight-semibold);
    letter-spacing: 0.05em;
    text-transform: uppercase;
}

.language-group-heading:first-child {
    margin-top: var(--app-space-xs);
}

.language-chip-group {
    display: flex;
    flex-wrap: wrap;
    gap: var(--app-space-lg);
}

.language-chip {
    display: inline-flex;
    flex: 0 1 auto;
    flex-wrap: wrap;
    align-items: stretch;
    min-width: 0;
    width: auto;
    max-width: 100%;
    border: var(--app-hairline-height) solid var(--ui-border);
    border-radius: var(--app-radius-2xl);
    background: var(--ui-bg);
    overflow: hidden;

    @include transition-properties($ease-quick, border-color, background-color);
}

.language-chip:hover:not(.is-disabled) {
    border-color: color-mix(in oklab, var(--ui-border) 60%, var(--ui-text-muted));
}

/* A selected chip is pressed in like every other choice (`.app-choice`). */
.language-chip.is-selected {
    border-color: var(--app-choice-selected-border);
    background: var(--app-choice-selected-bg);
}

.language-chip.is-disabled {
    opacity: var(--app-opacity-disabled);
}

.language-chip-toggle {
    display: inline-flex;
    flex: 1 1 auto;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-sm);
    min-width: 0;
    max-width: 100%;
    padding: var(--app-space-md) var(--app-space-9xl);
    border: 0;
    background: transparent;
    color: var(--ui-text);
    font-size: var(--app-text-size-kicker);
    font-weight: normal;
    line-height: var(--app-line-height-text);
    text-align: start;
    white-space: normal;
    cursor: pointer;
}

.chip-name {
    min-width: 0;
    overflow-wrap: anywhere;
}

.language-chip.is-selected .language-chip-toggle {
    color: var(--ui-text-highlighted);
}

.language-chip-toggle[aria-disabled='true'] {
    cursor: default;
}

.language-chip-toggle:disabled {
    cursor: not-allowed;
}

.language-chip-toggle:focus-visible {
    outline: 2px solid var(--ui-primary);
    outline-offset: -2px;
}

.chip-primary-badge {
    padding: var(--app-space-3xs) var(--app-space-lg);
    border: var(--app-hairline-height) solid color-mix(in oklab, var(--ui-primary) 30%, transparent);
    border-radius: var(--app-radius-full);
    background: var(--app-accent-soft-bg);
    color: var(--ui-primary);
    font-size: var(--app-text-size-tiny);
    font-weight: var(--app-font-weight-semibold);
    letter-spacing: 0.04em;
    line-height: var(--app-line-height-tight);
    text-transform: uppercase;
}

.chip-promote-button {
    display: inline-flex;
    flex: 1 1 auto;
    align-items: center;
    gap: var(--app-space-3xs);
    align-self: stretch;
    min-width: 0;
    max-width: calc(100% + var(--app-hairline-height));
    margin-block-start: calc(var(--app-hairline-height) * -1);
    margin-inline-start: calc(var(--app-hairline-height) * -1);
    padding: var(--app-space-md) var(--app-space-6xl);
    border: 0;
    border-block-start: var(--app-hairline-height) solid var(--app-choice-selected-border);
    border-inline-start: var(--app-hairline-height) solid var(--app-choice-selected-border);
    background: transparent;
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-micro);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-snug);
    text-align: start;
    white-space: normal;
    overflow-wrap: anywhere;
    cursor: pointer;

    @include transition-properties($ease-quick, color, background-color);
}

.chip-promote-button:hover {
    background: var(--app-accent-soft-bg);
    color: var(--ui-primary);
}

.chip-promote-button:focus-visible {
    outline: 2px solid var(--ui-primary);
    outline-offset: -2px;
}

.chip-code {
    padding-inline-start: var(--app-space-sm);
    border-inline-start: var(--app-hairline-height) solid var(--ui-border);
    color: var(--ui-text-dimmed);
    font-size: var(--app-text-size-tiny);
    font-variant-numeric: tabular-nums;
    letter-spacing: 0.04em;
}

.chip-code.is-selected {
    border-color: var(--app-choice-selected-border);
    color: var(--ui-text-muted);
}

.chip-state {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-3xs);
    padding-inline-start: var(--app-space-sm);
    border-inline-start: var(--app-hairline-height) solid var(--ui-border);
    font-size: var(--app-text-size-micro);
    color: var(--ui-text-muted);
}

.chip-state.is-error {
    color: var(--ui-error);
}

.language-empty {
    padding: var(--app-space-6xl);
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-kicker);
    text-align: center;
}

.ocr-progress-panel {
    width: min(var(--app-content-width-sm), 100%);
    margin-inline: auto;
    padding: var(--app-space-6xl) 0;
}

.progress-text {
    font-size: var(--app-text-size-kicker);
    color: var(--ui-text-muted);
    text-align: center;
}

.ocr-results-panel {
    padding: var(--app-space-6xl) 0;
    text-align: center;
}

.results-icon {
    color: var(--ui-success);
}

.results-icon.is-warning {
    color: var(--ui-warning);
}

.results-text {
    font-size: var(--app-text-size-body);
    color: var(--ui-text);
}

/* One warning per line in a bounded box; a run with many affected pages
   scrolls here instead of stretching the dialog. */
.results-warning {
    display: flex;
    align-items: flex-start;
    align-self: stretch;
    gap: var(--app-space-sm);
    margin-block-start: var(--app-space-3xl);
    padding: var(--app-space-3xl) var(--app-space-3xl) var(--app-space-3xl) var(--app-space-6xl);
    border: var(--app-hairline-height) solid color-mix(in oklab, var(--ui-warning) 35%, transparent);
    border-radius: var(--app-radius-md);
    background: color-mix(in oklab, var(--ui-warning) 8%, transparent);
    color: var(--ui-text);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-body);
    text-align: start;
}

.results-warning-text {
    flex: 1;
    min-width: 0;
    max-block-size: calc(var(--app-line-height-body) * 10em);
    overflow-y: auto;
    overflow-wrap: anywhere;
    white-space: pre-line;
}

.error {
    display: flex;
    align-items: flex-start;
    gap: var(--app-space-3xl);
    color: var(--ui-error);
    font-size: var(--app-text-size-kicker);
}

.error-content {
    min-width: 0;
    align-items: flex-start;
}

.error-text {
    align-self: stretch;
    overflow-wrap: anywhere;
    white-space: pre-line;
}

.error-retry-hint {
    color: var(--ui-text-muted);
}

.copy-logs {
    align-self: flex-start;
    width: auto;
    flex: none;
}
</style>
