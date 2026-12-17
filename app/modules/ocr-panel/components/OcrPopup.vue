<template>
    <AppModal
        v-if="props.workingCopyPath"
        :open="isOpen"
        :title="languagePage && isCompactViewport ? t('ocr.languages') : t('ocr.runTitle')"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
        :content-class="ocrDialogClasses.content"
        :body-class="ocrDialogClasses.body"
        header-class="ocr-dialog-header"
        close-class="ocr-dialog-close"
        footer-class="ocr-dialog-footer"
        @update:open="updateDialogOpen"
    >
        <template
            v-if="isCompactViewport && languagePage"
            #close
        >
            <AppButton
                data-slot="close"
                class="app-task-back"
                color="neutral"
                variant="ghost"
                icon="i-ph-arrow-left"
                :aria-label="t('common.back')"
            />
        </template>
        <template #description>
            <span class="app-visually-hidden">
                {{ t('ocr.dialogDescription') }}
            </span>
        </template>

        <template #body>
            <div
                class="ocr-body"
                :class="{ 'is-configuring': isConfiguring }"
            >
                <!-- Configuration stays editable after an OCR error so errors remain recoverable -->
                <template v-if="isConfiguring">
                    <div
                        v-show="!isCompactViewport || !languagePage"
                        class="ocr-settings app-scrollbar app-scroll-region--balanced"
                    >
                        <div
                            v-if="viewState === 'error'"
                            class="error"
                            role="alert"
                            aria-live="assertive"
                        >
                            <AppIcon
                                name="i-ph-warning-circle"
                                class="error-icon"
                            />
                            <div class="error-content">
                                <span class="error-text">{{ effectiveError }}</span>
                                <span
                                    v-if="hasLanguageDownloadFailure"
                                    class="app-inspector-note error-retry-hint"
                                >
                                    {{ t('ocr.languagePicker.retryDownload') }}
                                </span>
                                <AppTooltip
                                    :text="copyLogsTooltip"
                                    :delay-duration="1200"
                                >
                                    <AppButton
                                        icon="i-ph-copy"
                                        variant="ghost"
                                        color="neutral"
                                        size="xs"
                                        class="copy-logs"
                                        :loading="isCopyingLogs"
                                        :aria-label="t('ocr.copyLogs')"
                                        @click="handleCopyLogs"
                                    />
                                </AppTooltip>
                            </div>
                        </div>

                        <button
                            v-if="isCompactViewport"
                            ref="languageSummaryRef"
                            type="button"
                            class="language-summary"
                            @click="languagePage = true"
                        >
                            <span
                                ><strong>{{ t('ocr.languages') }}</strong
                                ><span>{{ selectedLanguageSummary }}</span></span
                            >
                            <AppIcon
                                name="i-ph-caret-right"
                                class="compact-topbar-icon ocr-summary-chevron"
                            />
                        </button>

                        <div class="section">
                            <AppRadioGroup
                                v-model="pageRangeModel"
                                :name="pageRangeRadioName"
                                :legend="t('ocr.pages')"
                                :aria-label="t('ocr.pages')"
                                :items="pageRangeOptions"
                                variant="table"
                                :orientation="isCompactViewport ? 'vertical' : 'horizontal'"
                                indicator="hidden"
                                class="ocr-segmented"
                                legend-class="app-inspector-title ocr-setting-legend"
                            />
                            <div
                                class="custom-range-reveal"
                                :class="{ 'is-open': showCustomRange }"
                            >
                                <div class="custom-range-reveal-inner">
                                    <AppInput
                                        v-model="customRangeModel"
                                        :placeholder="t('ocr.customRangePlaceholder')"
                                        :aria-label="t('ocr.customRange')"
                                        class="custom-input"
                                        :disabled="!showCustomRange"
                                        :tabindex="showCustomRange ? 0 : -1"
                                        :aria-hidden="!showCustomRange"
                                    />
                                </div>
                            </div>
                        </div>

                        <div class="section">
                            <AppRadioGroup
                                v-model="supersessionChoiceModel"
                                :name="supersessionRadioName"
                                :aria-label="t('ocr.supersession.label')"
                                :items="supersessionChoiceItems"
                                :variant="isTouchControls ? 'card' : 'list'"
                                class="ocr-list-radio"
                                legend-class="app-inspector-title ocr-setting-legend"
                            >
                                <template #legend>
                                    {{ t('ocr.supersession.label') }}
                                    <OcrSettingHelpTooltip
                                        v-if="!isCompactViewport"
                                        :trigger-label="t('ocr.settingHelpAria', { setting: t('ocr.supersession.label') })"
                                        :options="supersessionPolicyHelpItems"
                                    />
                                </template>
                                <template #description="{ item }">
                                    <span class="app-inspector-note policy-option-description">{{ item.description }}</span>
                                </template>
                            </AppRadioGroup>
                            <AppCollapsible
                                v-if="supersessionChoiceModel === 'repeat'"
                                v-model:open="repeatAdvancedOpen"
                                :unmount-on-hide="false"
                                class="supersession-advanced"
                            >
                                <template #default="{ open: isAdvancedOpen }">
                                    <button
                                        type="button"
                                        class="app-disclosure supersession-advanced-toggle"
                                        :aria-expanded="isAdvancedOpen ? 'true' : 'false'"
                                    >
                                        <AppIcon
                                            :name="isAdvancedOpen ? 'i-ph-caret-down' : 'i-ph-caret-right'"
                                            class="ocr-disclosure-icon"
                                            aria-hidden="true"
                                        />
                                        <span>{{ t('ocr.supersession.advanced') }}</span>
                                    </button>
                                </template>
                                <template #content>
                                    <div class="supersession-advanced-content">
                                        <AppCheckbox
                                            :model-value="replaceOnlyEvbModel"
                                            :label="t('ocr.supersession.onlyEvb')"
                                            :variant="isTouchControls ? 'card' : 'list'"
                                            class="ocr-checkbox"
                                            @update:model-value="replaceOnlyEvbModel = $event === true"
                                        />
                                    </div>
                                </template>
                            </AppCollapsible>
                        </div>

                        <button
                            v-if="isCompactViewport"
                            type="button"
                            class="app-disclosure recognition-toggle"
                            :aria-expanded="recognitionOpen"
                            @click="recognitionOpen = !recognitionOpen"
                        >
                            <AppIcon :name="recognitionOpen ? 'i-ph-caret-down' : 'i-ph-caret-right'" />
                            <span>{{ t('ocr.recognitionOptions') }}: {{ recognitionSummary }}</span>
                        </button>
                        <template v-if="!isCompactViewport || recognitionOpen">
                            <div class="section">
                                <AppRadioGroup
                                    v-model="qualityProfileModel"
                                    :name="qualityProfileRadioName"
                                    :legend="t('ocr.qualityProfile.label')"
                                    :aria-label="t('ocr.qualityProfile.label')"
                                    :items="qualityProfileItems"
                                    variant="table"
                                    :orientation="isCompactViewport ? 'vertical' : 'horizontal'"
                                    indicator="hidden"
                                    class="ocr-segmented"
                                    legend-class="app-inspector-title ocr-setting-legend"
                                >
                                    <template #legend>
                                        {{ t('ocr.qualityProfile.label') }}
                                        <OcrSettingHelpTooltip
                                            :trigger-label="t('ocr.settingHelpAria', { setting: t('ocr.qualityProfile.label') })"
                                            :options="qualityProfileHelpItems"
                                        />
                                    </template>
                                </AppRadioGroup>
                            </div>

                            <div class="section-row">
                                <div class="section">
                                    <AppRadioGroup
                                        v-model="preprocessingModeModel"
                                        :name="preprocessingRadioName"
                                        :legend="t('ocr.preprocessing.label')"
                                        :aria-label="t('ocr.preprocessing.label')"
                                        :items="preprocessingModeItems"
                                        variant="table"
                                        orientation="horizontal"
                                        indicator="hidden"
                                        class="ocr-segmented"
                                        legend-class="app-inspector-title ocr-setting-legend"
                                    >
                                        <template #legend>
                                            {{ t('ocr.preprocessing.label') }}
                                            <OcrSettingHelpTooltip
                                                :trigger-label="t('ocr.settingHelpAria', { setting: t('ocr.preprocessing.label') })"
                                                :options="preprocessingModeHelpItems"
                                            />
                                        </template>
                                    </AppRadioGroup>
                                </div>

                                <div class="section">
                                    <div class="app-inspector-title ocr-setting-legend">
                                        <label :for="pageSegmentationModeId">{{ t('ocr.pageSegmentation.label') }}</label>
                                        <OcrSettingHelpTooltip
                                            :trigger-label="t('ocr.settingHelpAria', { setting: t('ocr.pageSegmentation.label') })"
                                            :options="pageSegmentationHelpItems"
                                        />
                                    </div>
                                    <AppSelect
                                        :id="pageSegmentationModeId"
                                        v-model="pageSegmentationModeSelectValue"
                                        :aria-label="t('ocr.pageSegmentation.label')"
                                        :items="pageSegmentationItems"
                                        class="ocr-layout-select"
                                    />
                                </div>
                            </div>
                        </template>
                    </div>
                    <div
                        v-show="!isCompactViewport || languagePage"
                        class="section language-picker"
                    >
                        <div class="language-picker-header">
                            <div class="language-picker-heading">
                                <span
                                    v-if="!isCompactViewport"
                                    class="app-inspector-title ocr-setting-legend"
                                    >{{ t('ocr.languages') }}</span
                                >
                                <span class="app-inspector-note language-selection-count">
                                    {{
                                        t('ocr.languagePicker.selectionCount', {
                                            selected: selectedLanguagesModel.length,
                                            max: maxLanguagesPerPage,
                                        })
                                    }}
                                </span>
                            </div>
                            <AppSearchInput
                                v-if="showLanguageSearch || languageInventoryState === 'loading'"
                                :disabled="!showLanguageSearch"
                                v-model="languageSearchQueryModel"
                                icon="i-ph-magnifying-glass"
                                :placeholder="isCompactViewport ? t('sidebar.search') : t('ocr.languagePicker.searchPlaceholder')"
                                :aria-label="t('ocr.languagePicker.searchPlaceholder')"
                                enterkeyhint="search"
                                class="language-search"
                            />
                        </div>
                        <div
                            ref="languagePickerListRef"
                            class="language-picker-list app-scrollbar app-scroll-region--balanced"
                        >
                            <p
                                v-if="languageInventoryState === 'loading'"
                                class="app-inspector-note language-inventory-status"
                                role="status"
                                aria-live="polite"
                            >
                                {{ t('ocr.languagePicker.inventoryLoading') }}
                            </p>
                            <p
                                v-else-if="languageInventoryState === 'unavailable'"
                                class="app-inspector-note language-inventory-status"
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
                                                @click="handleToggleLanguageChip(item.value, $event)"
                                            >
                                                <span class="chip-name">{{ item.label }}</span>
                                                <span
                                                    class="chip-code"
                                                    :class="{ 'is-selected': item.isSelected }"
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
                                                    :class="{ 'is-error': item.modelState === 'error' }"
                                                >
                                                    <AppIcon
                                                        :name="getLanguageModelStateIcon(item.modelState)"
                                                        class="chip-state-icon"
                                                        :class="{ 'app-spin': item.modelState === 'downloading' }"
                                                        aria-hidden="true"
                                                    />
                                                    <span
                                                        :class="{
                                                            'app-visually-hidden':
                                                                isTouchControls && group.key === 'missing' && item.modelState === 'missing',
                                                        }"
                                                    >
                                                        {{ t(getLanguageModelStateLabelKey(item.modelState), undefined) }}
                                                    </span>
                                                </span>
                                            </button>
                                            <button
                                                v-if="item.isSelected && !item.isPrimary"
                                                type="button"
                                                class="chip-promote-button"
                                                :aria-label="t('ocr.languagePicker.makePrimaryAria', { language: item.label })"
                                                @click="handlePromotePrimaryLanguage(item.value)"
                                            >
                                                <AppIcon
                                                    name="i-ph-arrow-up"
                                                    class="chip-state-icon"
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
                                class="app-inspector-note language-empty"
                            >
                                {{ t('ocr.languagePicker.noResults') }}
                            </p>
                            <p
                                v-if="hasMultipleSelectedLanguages"
                                class="app-inspector-note language-multilingual-note"
                                role="note"
                            >
                                <AppIcon
                                    name="i-ph-info"
                                    class="language-multilingual-note-icon"
                                    aria-hidden="true"
                                />
                                <span>{{ t('ocr.languagePicker.multiLanguageNote') }}</span>
                            </p>
                        </div>
                    </div>
                </template>

                <div
                    v-else-if="viewState === 'running' || viewState === 'applying'"
                    class="ocr-progress-panel"
                    role="status"
                    aria-live="polite"
                >
                    <AppProgressBar :value="progressPercent" />
                    <span
                        v-if="isCompactViewport"
                        class="app-visually-hidden"
                        >{{
                            viewState === 'applying'
                                ? applyingStatusText
                                : progressPercent === null
                                  ? progressStatusText
                                  : `${Math.floor(progressPercent / 10) * 10}%`
                        }}</span
                    >
                    <span
                        class="app-inspector-note progress-text"
                        :aria-hidden="isCompactViewport ? 'true' : undefined"
                    >
                        <I18nT
                            v-if="viewState === 'running' && progress.phase === 'processing'"
                            keypath="ocr.processingPages"
                            scope="global"
                        >
                            <template #processed>
                                <span
                                    class="progress-page-count"
                                    :style="{ minInlineSize: `${String(progress.totalPages).length}ch` }"
                                    >{{ progress.processedCount }}</span
                                >
                            </template>
                            <template #total>
                                <span class="progress-page-count">{{ progress.totalPages }}</span>
                            </template>
                        </I18nT>
                        <template v-else>{{ viewState === 'applying' ? applyingStatusText : progressStatusText }}</template>
                    </span>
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
                    class="ocr-results-panel"
                    role="status"
                    aria-live="polite"
                >
                    <AppIcon
                        :name="hasResultWarning ? 'i-ph-warning-circle' : 'i-ph-check-circle'"
                        :class="['results-icon', { 'is-warning': hasResultWarning }]"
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
                            <AppButton
                                icon="i-ph-copy"
                                variant="ghost"
                                color="neutral"
                                size="xs"
                                class="copy-logs"
                                :loading="isCopyingLogs"
                                :aria-label="t('ocr.copyLogs')"
                                @click="handleCopyLogs"
                            />
                        </AppTooltip>
                    </div>
                </div>

                <p
                    v-if="isInstalledAndroidApp() && (viewState === 'running' || viewState === 'applying')"
                    class="app-inspector-note"
                >
                    {{ t('androidShell.foregroundJobHint') }}
                </p>
            </div>
        </template>

        <template
            v-if="!isCompactViewport || !languagePage"
            #footer
        >
            <template v-if="viewState === 'running' || viewState === 'applying'">
                <AppButton
                    v-if="viewState === 'running'"
                    color="neutral"
                    variant="outline"
                    icon="i-ph-x"
                    :label="t('ocr.cancel')"
                    :disabled="progress.status === 'cancel-requested' && !effectiveError"
                    @click="handleCancel"
                />
                <AppButton
                    color="neutral"
                    variant="outline"
                    :label="t('common.hide')"
                    @click="isOpen = false"
                />
            </template>
            <template v-else-if="viewState === 'results'">
                <AppButton
                    color="neutral"
                    variant="outline"
                    :label="t('common.close')"
                    @click="isOpen = false"
                />
                <AppButton
                    color="primary"
                    icon="i-ph-file-text"
                    :label="t('ocr.exportDocx')"
                    :disabled="props.isExportingDocx || !props.workingCopyPath"
                    @click="handleExportDocx"
                />
            </template>
            <template v-else>
                <AppButton
                    v-if="!isCompactViewport"
                    color="neutral"
                    variant="outline"
                    :label="t('common.cancel')"
                    @click="isOpen = false"
                />
                <AppButton
                    color="primary"
                    class="ocr-start ocr-run-button"
                    :class="{ 'has-download': hasSelectedLanguageDownload }"
                    :data-download-label="t('ocr.languagePicker.downloadAndStart')"
                    :disabled="!canRunOcr"
                    @click="handleRunOcr"
                >
                    <span class="ocr-start-content">
                        <AppIcon
                            name="i-ph-play"
                            class="ocr-start-icon"
                        />
                        <span>{{
                            hasSelectedLanguageDownload
                                ? t('ocr.languagePicker.downloadAndStart')
                                : t('ocr.languagePicker.startWithoutDownload')
                        }}</span>
                    </span>
                </AppButton>
            </template>
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import type { TDocumentRef } from '@contracts/documentRef';
import type { TOcrPreprocessingMode, TOcrQualityProfile } from '@contracts/electronApiOcr';
import type { TOcrLanguageCode } from '@contracts/ocrLanguages';
import type { TTranslationKey } from '@i18n-app';
import AppProgressBar from '@app/components/AppProgressBar.vue';
import OcrSettingHelpTooltip from '@app/modules/ocr-panel/components/OcrSettingHelpTooltip.vue';
import { OCR_PAGE_SEGMENTATION_AUTOMATIC_VALUE } from '@app/modules/ocr-panel/runtime/ocrPopupSettings';
import type { TOcrLanguageModelDisplayState, TOcrPopupPresenter } from '@app/modules/ocr-panel/runtime/useOcrPopupPresenter';
import type { TOcrPageRange } from '@app/utils/ocr/ocrTypes';
import AppSearchInput from '@app/components/AppSearchInput.vue';
import { useMediaQuery } from '@vueuse/core';
import { useCompactViewport } from '@app/composables/useCompactViewport';
import { I18nT } from 'vue-i18n';
import { useBackDismissal } from '@app/composables/androidBackStack';
import { OCR_LANGUAGE_NAME_KEYS } from '@app/modules/ocr-panel/runtime/ocrPopupLanguagePicker';
import { isInstalledAndroidApp } from '@app/utils/platform';

const { t } = useTypedI18n();
const { isCompactViewport } = useCompactViewport();
const isCoarsePointer = useMediaQuery('(pointer: coarse)');
const isTouchControls = computed(() => isCompactViewport.value || isCoarsePointer.value);
type TOcrPageSegmentationLabelKey = Extract<TTranslationKey, `ocr.pageSegmentation.options.${string}`>;
type TOcrPageSegmentationHelpKey = Extract<TTranslationKey, `ocr.pageSegmentation.help.${string}`>;
type TOcrSupersessionChoice = 'missing-only' | 'repeat';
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
}

const props = defineProps<IProps>();

const emit = defineEmits<{
    'update:open': [value: boolean];
    'export-docx': [selectedLanguages: string[]];
}>();

const pageSegmentationModeId = useId();
const pageRangeRadioName = `pageRange-${useId()}`;
const supersessionRadioName = `ocrSupersessionPolicy-${useId()}`;
const qualityProfileRadioName = `ocrQualityProfile-${useId()}`;
const preprocessingRadioName = `ocrPreprocessingMode-${useId()}`;

// The run, its progress and its results are the document's. Whether this
// view's dialog is open, and what only this view knows, stay here.
// Callers key OcrPopup per presenter instance so each document run owns its dialog.
const {
    progress,
    progressPercent,
    showCustomRange,
    isCopyingLogs,
    copyLogsTooltip,
    progressStatusText,
    applyingStatusText,
    languageSearchQueryModel,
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
} = props.presenter.createViewState({
    disabled: () => props.disabled ?? false,
    externalError: () => props.externalError,
    open: () => props.open,
    setOpen: (value) => emit('update:open', value),
});

function handleExportDocx() {
    emit('export-docx', getExportLanguages());
    isOpen.value = false;
}

const isConfiguring = computed(() => viewState.value === 'configure' || viewState.value === 'error');
const ocrDialogClasses = computed(() => ({
    content: ['ocr-dialog-content', { 'is-configuring': isConfiguring.value, 'is-compact': isCompactViewport.value }],
    body: ['ocr-dialog-body', { 'app-task-page-panel': isCompactViewport.value }],
}));

const languagePage = ref(false);
const recognitionOpen = ref(false);
const languageSummaryRef = useTemplateRef<HTMLButtonElement>('languageSummaryRef');
const selectedLanguageSummary = computed(() =>
    selectedLanguagesModel.value
        .map((code, index) => {
            const item = languagePickerItems.value.find((candidate) => candidate.value === code);
            return [
                t(OCR_LANGUAGE_NAME_KEYS[code], undefined),
                index === 0 ? t('ocr.languagePicker.primaryBadge') : '',
                item && item.modelState !== 'ready' ? t(getLanguageModelStateLabelKey(item.modelState), undefined) : '',
            ]
                .filter(Boolean)
                .join(' · ');
        })
        .join(', '),
);
const recognitionSummary = computed(() =>
    [
        qualityProfileItems.value.find((item) => item.value === qualityProfileModel.value)?.label,
        preprocessingModeItems.value.find((item) => item.value === preprocessingModeModel.value)?.label,
        pageSegmentationItems.value.find((item) => item.value === pageSegmentationModeSelectValue.value)?.label,
    ]
        .filter(Boolean)
        .join(' · '),
);
function closeLanguagePage() {
    languagePage.value = false;
    languageSearchQueryModel.value = '';
    void nextTick(() => languageSummaryRef.value?.focus());
}
useBackDismissal(languagePage, closeLanguagePage);
function updateDialogOpen(open: boolean) {
    if (!open && languagePage.value && isCompactViewport.value) {
        closeLanguagePage();
    } else {
        isOpen.value = open;
    }
}
watch([isOpen, isCompactViewport], ([open, compact]) => {
    if (!open || !compact) {
        languagePage.value = false;
        recognitionOpen.value = false;
    }
});

const repeatAdvancedOpen = ref(false);
const languagePickerListRef = useTemplateRef<HTMLElement>('languagePickerListRef');

async function focusLanguageChipToggle(code: TOcrLanguageCode, options?: FocusOptions) {
    await nextTick();
    languagePickerListRef.value?.querySelector<HTMLButtonElement>(`[data-language-code="${code}"] .language-chip-toggle`)?.focus(options);
}

async function handleToggleLanguageChip(code: TOcrLanguageCode, event: MouseEvent) {
    if (event.detail === 0) {
        toggleLanguageSelection(code);
        await focusLanguageChipToggle(code);
        return;
    }

    const list = languagePickerListRef.value;
    const scrollRegion = list && list.scrollHeight > list.clientHeight ? list : list?.closest<HTMLElement>('.ocr-dialog-body');
    const scrollTop = scrollRegion?.scrollTop ?? 0;
    toggleLanguageSelection(code);
    await focusLanguageChipToggle(code, { preventScroll: true });
    if (scrollRegion) {
        scrollRegion.scrollTop = scrollTop;
    }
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
            legend:
                group.key === 'missing' || group.key === 'unavailable'
                    ? t(`ocr.languageModelState.${group.key}`, undefined)
                    : t(`ocr.languagePicker.groups.${group.key}`, undefined),
            items: group.items,
        })),
);

const pageRangeOptions = computed<Array<{ value: TOcrPageRange; label: string }>>(() => [
    { value: 'all', label: t('ocr.allPages', { total: props.totalPages }) },
    { value: 'current', label: t('ocr.currentPage', { page: props.currentPage }) },
    { value: 'custom', label: t('ocr.customRange') },
]);
const qualityProfileItems = computed(() =>
    ocrQualityProfileOptions.map((profile) => ({ value: profile, label: t(`ocr.qualityProfile.options.${profile}`, undefined) })),
);
const preprocessingModeItems = computed(() =>
    ocrPreprocessingModeOptions.map((mode) => ({ value: mode, label: t(`ocr.preprocessing.options.${mode}`, undefined) })),
);
const supersessionChoiceItems = computed(() =>
    ocrSupersessionChoices.map((choice) => ({
        value: choice,
        label: t(`ocr.supersession.primaryOptions.${choice}`, undefined),
        description: t(`ocr.supersession.primaryDescriptions.${choice}`, undefined),
    })),
);
const supersessionPolicyHelpItems = computed(() =>
    supersessionChoiceItems.value.map(({ value, label, description }) => ({
        id: value,
        label,
        description,
    })),
);
const pageSegmentationItems = computed(() =>
    ocrPageSegmentationOptions.map((option) => ({
        value: option.value === '' ? OCR_PAGE_SEGMENTATION_AUTOMATIC_VALUE : option.value,
        label: t(option.labelKey, undefined),
    })),
);
const qualityProfileHelpItems = computed(() =>
    ocrQualityProfileOptions.map((profile) => ({
        id: profile,
        label: t(`ocr.qualityProfile.options.${profile}`, undefined),
        description: t(`ocr.qualityProfile.help.${profile}`, undefined),
    })),
);
const preprocessingModeHelpItems = computed(() =>
    ocrPreprocessingModeOptions.map((mode) => ({
        id: mode,
        label: t(`ocr.preprocessing.options.${mode}`, undefined),
        description: t(`ocr.preprocessing.help.${mode}`, undefined),
    })),
);
const pageSegmentationHelpItems = computed(() =>
    ocrPageSegmentationOptions.map((option) => ({
        id: option.value || OCR_PAGE_SEGMENTATION_AUTOMATIC_VALUE,
        label: t(option.labelKey, undefined),
        description: t(option.helpKey, undefined),
    })),
);
const languageModelStateIcons: Record<TOcrLanguageModelDisplayState, string> = {
    ready: 'i-ph-check-circle',
    missing: 'i-ph-download-simple',
    downloading: 'i-ph-circle-notch',
    error: 'i-ph-warning-circle',
    unavailable: 'i-ph-question',
};

function normalizeLanguageModelState(state: string): TOcrLanguageModelDisplayState {
    return state in languageModelStateIcons ? (state as TOcrLanguageModelDisplayState) : 'unavailable';
}

function getLanguageModelStateLabelKey(state: string): TOcrLanguageModelStateLabelKey {
    return `ocr.languageModelState.${normalizeLanguageModelState(state)}`;
}

function getLanguageModelStateIcon(state: string) {
    return languageModelStateIcons[normalizeLanguageModelState(state)];
}
</script>

<style scoped>
.ocr-body {
    display: flex;
    flex: 1;
    flex-direction: column;
    gap: var(--app-space-12xl);
    min-height: 0;
}

.ocr-settings {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-12xl);
}

.error-icon {
    flex-shrink: 0;
    width: var(--app-control-icon-sm);
    height: var(--app-control-icon-sm);
    margin-top: var(--app-space-3xs);
}

.ocr-summary-chevron,
.ocr-disclosure-icon {
    flex-shrink: 0;
}

.ocr-disclosure-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
}

.chip-state-icon {
    flex-shrink: 0;
    width: var(--app-control-icon-xs);
    height: var(--app-control-icon-xs);
}

:where(.ocr-checkbox) :deep([data-slot='label']),
:where(.ocr-list-radio) :deep([data-slot='label']) {
    font-weight: 400;
}

.ocr-list-radio :deep([data-slot='fieldset']) {
    row-gap: var(--app-space-3xl);
}

.ocr-list-radio :deep([data-slot='container']) {
    margin-top: var(--app-space-3xs);
}

/* Configure owns a bounded frame from the first paint. The language list
   loads and filters inside it; progress and results still size to content. */
:global(.ocr-dialog-content) {
    container: ocr-dialog / inline-size;
    width: calc(100vw - var(--app-ocr-dialog-gutter-x));
    max-width: var(--app-content-width-md);
    max-height: calc(100dvh - var(--app-ocr-dialog-gutter-y));
}

:global(.ocr-dialog-content.is-configuring) {
    max-width: var(--app-ocr-dialog-max-width);
    min-height: var(--app-ocr-dialog-height);
    max-height: var(--app-ocr-dialog-height);
    top: var(--app-ocr-dialog-top);
    translate: -50% 0;
}

@media (width <= 30rem) {
    :global(.ocr-dialog-content) {
        width: var(--app-overlay-viewport-width);
    }
}

:global(.ocr-dialog-body) {
    min-height: 0;
    display: flex;
    flex-direction: column;
}

@container ocr-dialog (min-width: 60rem) {
    :global(.ocr-dialog-body) {
        overflow-y: hidden;
    }
}

:global(.ocr-dialog-footer) {
    min-block-size: calc(var(--app-control-height-sm) + 2 * var(--app-space-12xl));
    justify-content: flex-end;
    gap: var(--app-space-3xl);
}

/* Size for both localized actions before model availability is known.
   Otherwise the enabled download button can replace Cancel under the pointer. */
.ocr-start {
    display: inline-grid;
    grid-template-columns: minmax(0, max-content);
    justify-items: center;
    max-inline-size: 100%;
    text-align: center;
    overflow-wrap: anywhere;
}

.ocr-start::before,
.ocr-start-content {
    grid-area: 1 / 1;
}

.ocr-start::before {
    content: attr(data-download-label);
    visibility: hidden;
    padding-inline-start: calc(var(--app-icon-size-lg) + var(--app-space-xl));
}

.ocr-start-content {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-xl);
    min-inline-size: 0;
}

.ocr-start-icon {
    flex: none;
    inline-size: var(--app-icon-size-lg);
    block-size: var(--app-icon-size-lg);
}

.ocr-setting-legend,
:deep(.ocr-setting-legend) {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
    min-block-size: var(--app-control-height-xs);
    margin-block-end: var(--app-space-3xl);
}

.ocr-layout-select {
    width: 100%;
}

.ocr-segmented :deep([data-slot='fieldset']) {
    width: 100%;
}

.ocr-segmented :deep([data-slot='item']) {
    flex: 1 1 0%;
    align-items: center;
    justify-content: center;
    min-width: 0;
    min-block-size: var(--app-control-height-sm);
    padding: var(--app-space-sm) var(--app-space-3xl);
}

:where(.ocr-segmented) :deep([data-slot='label']) {
    width: 100%;
    text-align: center;
    white-space: normal;
    overflow-wrap: anywhere;
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    font-variant-numeric: tabular-nums;
    line-height: var(--app-line-height-text);
}

.custom-range-reveal {
    display: grid;
    grid-template-rows: 0fr;
    transition: grid-template-rows 0.18s ease;
}

.custom-range-reveal.is-open {
    grid-template-rows: 1fr;
    padding-block-start: var(--app-space-3xl);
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
}

.supersession-advanced {
    margin-block-start: var(--app-space-3xl);
}

.supersession-advanced-content {
    padding-block-start: var(--app-space-sm);
    padding-inline-start: var(--app-space-6xl);
}

.section-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: var(--app-space-12xl);
    align-items: start;
}

@container ocr-dialog (width <= 28rem) {
    .section-row {
        grid-template-columns: minmax(0, 1fr);
    }

    /* Share the row according to the longest word in each option. */
    .ocr-segmented :deep([data-slot='item']) {
        flex-basis: min-content;
        padding-inline: var(--app-space-sm);
    }

    :where(.ocr-segmented) :deep([data-slot='label']) {
        overflow-wrap: break-word;
    }
}

/* The heading keeps one line; the search takes the column's width below it. */
.language-picker-header {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    margin-block-end: var(--app-space-3xl);
}

.language-picker-heading {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-3xl);
}

.language-picker-heading .ocr-setting-legend {
    margin-block-end: 0;
}

.language-selection-count {
    flex: none;
    font-variant-numeric: tabular-nums;
}

.language-multilingual-note {
    display: flex;
    flex: none;
    align-items: flex-start;
    gap: var(--app-space-sm);
    margin: var(--app-space-3xl) 0 0;
    padding-block-start: var(--app-space-3xl);
    border-block-start: var(--app-hairline-height) solid var(--app-border);
}

.language-multilingual-note-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex: none;
    margin-block-start: var(--app-space-3xs);
    color: var(--app-text-muted);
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
    .ocr-body.is-configuring {
        display: grid;
        grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
        column-gap: var(--app-space-16xl);
    }

    .ocr-settings {
        overflow-y: auto;
        overscroll-behavior: contain;
    }

    .language-picker {
        display: flex;
        flex-direction: column;
        min-height: 0;
        border-inline-start: var(--app-hairline-height) solid var(--app-border);
        padding-inline-start: var(--app-space-16xl);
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
    text-align: center;
}

.language-group-heading {
    margin: var(--app-space-9xl) 0 var(--app-space-sm);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-snug);
}

.language-group-heading:first-child {
    margin-block-start: var(--app-space-xs);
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
    min-block-size: var(--app-control-height-sm);
    width: auto;
    max-width: 100%;
    border: var(--app-hairline-height) solid var(--app-border);
    border-radius: var(--app-control-radius);
    background: var(--app-bg);
    overflow: hidden;
    transition:
        border-color var(--app-transition-quick),
        background-color var(--app-transition-quick);
}

.language-chip:hover:not(.is-disabled, .is-selected) {
    border-color: color-mix(in oklab, var(--app-border) 60%, var(--app-text-muted));
    background: var(--app-sidebar-control-hover-bg);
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
    gap: var(--app-space-xs) var(--app-space-lg);
    min-width: 0;
    max-width: 100%;
    padding: var(--app-space-sm) var(--app-space-6xl);
    border: 0;
    background: transparent;
    color: var(--app-text);
    font-size: var(--app-text-size-body-sm);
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
    color: var(--app-text-highlighted);
}

.language-chip.is-selected .chip-name {
    font-weight: var(--app-font-weight-medium);
}

.language-chip-toggle[aria-disabled='true'] {
    cursor: default;
}

.language-chip-toggle:disabled {
    cursor: not-allowed;
}

.language-chip-toggle:focus-visible {
    outline: var(--app-drop-indicator-height) solid var(--app-primary);
    outline-offset: calc(var(--app-drop-indicator-height) * -1);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.chip-primary-badge {
    color: var(--app-primary);
    font-size: var(--app-text-size-micro);
    font-weight: var(--app-font-weight-semibold);
    line-height: var(--app-line-height-tight);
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
    padding: var(--app-space-sm) var(--app-space-6xl);
    border: 0;
    border-block-start: var(--app-hairline-height) solid color-mix(in oklab, var(--app-choice-selected-border) 65%, transparent);
    border-inline-start: var(--app-hairline-height) solid color-mix(in oklab, var(--app-choice-selected-border) 65%, transparent);
    background: transparent;
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-snug);
    text-align: start;
    white-space: normal;
    overflow-wrap: anywhere;
    cursor: pointer;
    transition:
        color var(--app-transition-quick),
        background-color var(--app-transition-quick);
}

.chip-promote-button:hover {
    background: var(--app-chrome-subtle-hover);
    color: var(--app-text-highlighted);
}

.chip-promote-button:focus-visible {
    outline: var(--app-drop-indicator-height) solid var(--app-primary);
    outline-offset: calc(var(--app-drop-indicator-height) * -1);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.chip-code {
    color: var(--app-text-dimmed);
    font-family: var(--app-font-mono);
    font-size: var(--app-text-size-micro);
    font-variant-numeric: tabular-nums;
    line-height: var(--app-line-height-tight);
}

.chip-code.is-selected {
    color: var(--app-text-muted);
}

.chip-state {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-3xs);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-micro);
    line-height: var(--app-line-height-tight);
}

.chip-state.is-error {
    color: var(--app-error);
}

.language-empty {
    padding: var(--app-space-6xl);
    text-align: center;
}

.ocr-progress-panel {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-9xl);
    width: min(var(--app-content-width-sm), 100%);
    margin-inline: auto;
    padding: var(--app-space-6xl) 0;
}

.progress-text {
    text-align: center;
}

.progress-page-count {
    display: inline-block;
    font-variant-numeric: tabular-nums;
    text-align: end;
}

.ocr-results-panel {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--app-space-9xl);
    padding: var(--app-space-6xl) 0;
    text-align: center;
}

.results-icon {
    width: var(--app-space-18xl);
    height: var(--app-space-18xl);
    color: var(--app-success);
}

.results-icon.is-warning {
    color: var(--app-warning);
}

.results-text {
    font-size: var(--app-text-size-body);
    color: var(--app-text);
}

/* One warning per line in a bounded box; a run with many affected pages
   scrolls here instead of stretching the dialog. */
.results-warning {
    display: flex;
    align-items: flex-start;
    align-self: stretch;
    gap: var(--app-space-sm);
    margin-block-start: var(--app-space-3xl);
    padding-block: var(--app-space-3xl);
    padding-inline: var(--app-space-6xl) var(--app-space-3xl);
    border: var(--app-hairline-height) solid color-mix(in oklab, var(--app-warning) 35%, transparent);
    border-radius: var(--app-radius-md);
    background: color-mix(in oklab, var(--app-warning) 8%, transparent);
    color: var(--app-text);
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
    color: var(--app-error);
    font-size: var(--app-text-size-kicker);
}

.error-content {
    display: flex;
    flex: 1;
    flex-direction: column;
    gap: var(--app-space-3xl);
    min-width: 0;
    align-items: flex-start;
}

.error-text {
    align-self: stretch;
    overflow-wrap: anywhere;
    white-space: pre-line;
}

.copy-logs {
    align-self: flex-start;
    width: auto;
    flex: none;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) {
    html[data-shell-runtime='browser'] .ocr-body {
        .supersession-advanced-toggle,
        .copy-logs,
        .language-chip-toggle,
        .chip-promote-button,
        & :deep(.custom-input input),
        & :deep(.ocr-layout-select),
        & .ocr-segmented :deep([data-slot='item']) {
            min-block-size: var(--app-compact-touch-target);
        }

        .copy-logs {
            min-inline-size: var(--app-compact-touch-target);
            justify-content: center;
        }

        .language-chip-group {
            align-items: stretch;
        }
    }
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .ocr-body {
        .language-picker-header {
            padding-block: var(--app-space-sm);
            background: var(--app-bg);
        }

        .ocr-settings,
        .language-picker-list {
            min-block-size: 0;
            overflow-y: auto;
            overscroll-behavior: contain;
        }

        .language-picker {
            display: flex;
            flex: 1 1 auto;
            min-block-size: 0;
            flex-direction: column;
        }

        .language-picker-list {
            flex: 1 1 auto;
        }

        /* Rows with a touch-target min-size must not shrink below their text inside a scrolling column. */
        .ocr-settings > *,
        .language-picker-list > * {
            flex-shrink: 0;
        }

        .language-summary,
        .recognition-toggle {
            display: flex;
            align-items: center;
            gap: var(--app-space-3xl);
            min-block-size: var(--app-compact-touch-target);
            width: 100%;
            text-align: start;
        }

        .language-summary {
            justify-content: space-between;
            padding: var(--app-space-3xl);
            border: 1px solid var(--app-border);
            border-radius: var(--app-radius-md);
        }

        .language-summary > span {
            display: flex;
            min-inline-size: 0;
            flex-direction: column;
            overflow-wrap: anywhere;
        }

        .language-picker-heading {
            flex-wrap: wrap;
            row-gap: var(--app-space-sm);
        }

        .language-picker-heading .ocr-setting-legend {
            max-inline-size: 100%;
            overflow-wrap: anywhere;
        }

        .language-selection-count {
            margin-inline-start: auto;
        }

        .language-chip-group {
            flex-direction: column;
        }

        .language-chip {
            width: 100%;
            flex-wrap: nowrap;
            scroll-margin-block-start: calc(2 * var(--app-compact-touch-target) + var(--app-space-3xl));
        }

        .language-chip-toggle,
        .chip-promote-button {
            scroll-margin-block-start: calc(2 * var(--app-compact-touch-target) + var(--app-space-12xl));
        }

        .language-chip.is-selected {
            flex-wrap: wrap;
        }

        .language-chip.is-selected .language-chip-toggle,
        .language-chip.is-selected .chip-promote-button {
            flex: 1 0 100%;
        }

        .chip-promote-button {
            flex: 0 0 auto;
            min-inline-size: var(--app-compact-touch-target);
            justify-content: center;
        }

        .chip-code {
            order: 1;
            margin-inline-start: auto;
        }
    }
}

:global(.ocr-dialog-content.is-compact .ocr-dialog-footer) {
    padding: var(--app-space-3xl) var(--app-space-6xl);
}

:global(.ocr-dialog-content.is-compact .ocr-dialog-header) {
    padding: var(--app-space-3xl) var(--app-space-6xl);
}

:global(.ocr-dialog-content.is-compact .ocr-dialog-footer button) {
    flex: 1 1 auto;
}

:global(.ocr-dialog-content.is-compact .ocr-dialog-footer .ocr-run-button) {
    flex: 1 1 0;
    min-inline-size: min-content;
    max-inline-size: 100%;
    justify-content: center;
}

:global(.ocr-dialog-content.is-compact .ocr-run-button.has-download .ocr-start-icon) {
    display: none;
}

/* The full-screen task page owns its own inset. Drop the desktop centering. */
:global(.ocr-dialog-content.is-compact) {
    width: auto;
    max-width: none;
    max-height: none;
}

:global(.ocr-dialog-content.is-compact.is-configuring) {
    min-height: 0;
    max-height: none;
    max-width: none;
    top: 0;
    translate: none;
}
</style>
