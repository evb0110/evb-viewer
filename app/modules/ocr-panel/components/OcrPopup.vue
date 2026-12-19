<template>
    <AppModal
        v-if="props.workingCopyPath"
        :open="isOpen"
        :title="dialogTitle"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
        :content="{ onEscapeKeyDown: handleEscape }"
        content-class="ocr-dialog-content"
        :body-class="['ocr-dialog-body', { 'app-task-page-panel': isCompactViewport && isConfiguring }]"
        header-class="ocr-dialog-header"
        close-class="ocr-dialog-close"
        footer-class="ocr-dialog-footer"
        @update:open="updateDialogOpen"
    >
        <template
            v-if="isCompactViewport && editorPage"
            #close
        >
            <AppButton
                class="app-task-back"
                color="neutral"
                variant="ghost"
                icon="i-ph-arrow-left"
                :aria-label="t('common.back')"
            />
        </template>
        <template #description>
            <span
                v-if="!editorPage && props.documentTitle"
                class="ocr-document"
                :title="props.documentTitle"
                >{{ props.documentTitle }}</span
            >
            <span class="app-visually-hidden">{{ t('ocr.dialogDescription') }}</span>
        </template>

        <template #body>
            <div class="ocr-body">
                <template v-if="isConfiguring">
                    <OcrLanguagePicker
                        v-if="editorPage === 'languages'"
                        ref="languagePicker"
                        :view="view"
                        :touch="isTouchControls"
                    />

                    <div
                        v-else-if="editorPage === 'options'"
                        ref="options"
                        class="ocr-settings app-scrollbar"
                    >
                        <OcrSettingRow
                            v-model="qualityProfileModel"
                            :label="t('ocr.qualityProfile.label')"
                            :items="qualityProfileItems"
                        />
                        <OcrSettingRow
                            v-model="preprocessingModeModel"
                            :label="t('ocr.preprocessing.label')"
                            :items="preprocessingModeItems"
                        />
                        <OcrSettingRow
                            v-model="pageSegmentationModeSelectValue"
                            :label="t('ocr.pageSegmentation.label')"
                            :items="pageSegmentationItems"
                        />
                    </div>

                    <div
                        v-else
                        class="ocr-settings app-scrollbar"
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

                        <OcrSettingRow
                            v-model="pageRangeModel"
                            :label="t('ocr.pages')"
                            :items="pageRangeOptions"
                            :content="{ onCloseAutoFocus: focusCustomRange }"
                        />
                        <div
                            v-if="showCustomRange"
                            class="custom-range"
                        >
                            <AppInput
                                ref="rangeInput"
                                :model-value="customRangeModel"
                                :placeholder="t('ocr.customRangePlaceholder')"
                                :aria-label="t('ocr.customRange')"
                                :aria-describedby="rangeError ? rangeErrorId : undefined"
                                :aria-invalid="rangeError || undefined"
                                autocomplete="off"
                                class="custom-input"
                                @update:model-value="customRangeModel = $event.replaceAll('–', '-')"
                            />
                            <p
                                v-if="rangeError"
                                :id="rangeErrorId"
                                class="error"
                                role="alert"
                                >{{ t('ocr.invalidRange', { total: props.totalPages }) }}</p
                            >
                        </div>

                        <button
                            ref="languageSummary"
                            type="button"
                            class="ocr-link language-summary"
                            @click="openEditor('languages')"
                        >
                            <strong>{{ t('ocr.languages') }}</strong>
                            <span class="ocr-value">
                                <span>{{ selectedLanguageSummary }}</span>
                                <AppIcon
                                    name="i-ph-caret-right"
                                    aria-hidden="true"
                                />
                            </span>
                        </button>
                        <p
                            v-if="languageInventoryState === 'unavailable' && !effectiveError"
                            class="error"
                            role="alert"
                        >
                            {{ t('ocr.languagePicker.inventoryUnavailable') }}
                        </p>
                        <OcrSettingRow
                            v-model="supersessionPolicyModel"
                            :label="t('ocr.supersession.label')"
                            :items="supersessionPolicyItems"
                        />
                        <button
                            ref="optionsSummary"
                            type="button"
                            class="ocr-link recognition-toggle"
                            @click="openEditor('options')"
                        >
                            <strong>{{ t('ocr.options') }}</strong>
                            <span class="ocr-value">
                                <span>{{ recognitionSummary }}</span>
                                <AppIcon
                                    name="i-ph-caret-right"
                                    aria-hidden="true"
                                />
                            </span>
                        </button>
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
                        <AppTranslation
                            v-if="viewState === 'running' && progress.phase === 'processing'"
                            keypath="ocr.processingPages"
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
                        </AppTranslation>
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

        <template #footer>
            <template v-if="viewState === 'running' || viewState === 'applying'">
                <AppButton
                    v-if="viewState === 'running'"
                    color="neutral"
                    variant="ghost"
                    icon="i-ph-x"
                    :label="t('ocr.cancel')"
                    :disabled="progress.status === 'cancel-requested' && !effectiveError"
                    @click="handleCancel"
                />
                <AppButton
                    color="neutral"
                    variant="ghost"
                    :label="t('common.hide')"
                    @click="isOpen = false"
                />
            </template>
            <template v-else-if="viewState === 'results'">
                <AppButton
                    color="neutral"
                    variant="ghost"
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
            <template v-else-if="editorPage">
                <AppButton
                    v-if="editorPage === 'options'"
                    color="neutral"
                    variant="ghost"
                    wrap-label
                    :label="t('ocr.useDefaults')"
                    @click="resetOptions"
                />
                <AppButton
                    v-else
                    color="neutral"
                    variant="ghost"
                    wrap-label
                    :label="t('common.cancel')"
                    @click="closeEditor()"
                />
                <AppButton
                    class="ocr-done"
                    color="primary"
                    :label="t('ocr.done')"
                    :disabled="editorPage === 'languages' && languageInventoryState !== 'ready'"
                    @click="closeEditor(true)"
                />
            </template>
            <template v-else>
                <span
                    v-if="languageInventoryState === 'loading' || hasSelectedLanguageDownload"
                    class="ocr-download"
                    role="status"
                >
                    <template v-if="languageInventoryState === 'loading'">
                        <AppIcon
                            name="i-ph-circle-notch"
                            class="app-spin"
                            aria-hidden="true"
                        />
                        <span>{{ t('ocr.languagePicker.inventoryLoading') }}</span>
                    </template>
                    <template v-else>
                        <AppIcon
                            name="i-ph-download-simple"
                            aria-hidden="true"
                        />
                        <span>{{ t('ocr.languagePicker.packs', { count: languageDownloadCount }) }}</span>
                    </template>
                </span>
                <AppButton
                    color="neutral"
                    variant="ghost"
                    wrap-label
                    :label="t('common.cancel')"
                    @click="isOpen = false"
                />
                <AppButton
                    color="primary"
                    class="ocr-start ocr-run-button"
                    :aria-label="startLabel"
                    :data-download-label="t('ocr.languagePicker.downloadAndStart')"
                    :disabled="!canRunOcr"
                    @click="handleRunOcr"
                >
                    <span>{{ startLabel }}</span>
                </AppButton>
            </template>
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import type { TDocumentRef } from '@contracts/documentRef';
import type { TOcrPreprocessingMode, TOcrQualityProfile, TOcrTextSupersessionPolicy } from '@contracts/electronApiOcr';
import AppProgressBar from '@app/components/AppProgressBar.vue';
import OcrLanguagePicker from '@app/modules/ocr-panel/components/OcrLanguagePicker.vue';
import OcrSettingRow from '@app/modules/ocr-panel/components/OcrSettingRow.vue';
import { OCR_PAGE_SEGMENTATION_AUTOMATIC_VALUE } from '@app/modules/ocr-panel/runtime/ocrPopupSettings';
import type { TOcrPopupPresenter } from '@app/modules/ocr-panel/runtime/useOcrPopupPresenter';
import type { TOcrPageRange } from '@app/utils/ocr/ocrTypes';
import { useMediaQuery } from '@vueuse/core';
import { useCompactViewport } from '@app/composables/useCompactViewport';
import { useBackDismissal } from '@app/composables/androidBackStack';
import { OCR_LANGUAGE_NAME_KEYS } from '@app/modules/ocr-panel/runtime/ocrPopupLanguagePicker';
import { isInstalledAndroidApp } from '@app/utils/platform';

const { t } = useTypedI18n();
const { isCompactViewport } = useCompactViewport();
const isCoarsePointer = useMediaQuery('(pointer: coarse)');
const isTouchControls = computed(() => isCompactViewport.value || isCoarsePointer.value);

const ocrQualityProfileOptions = ['balanced', 'accurate', 'poor-scan'] as const satisfies readonly TOcrQualityProfile[];

const ocrPreprocessingModeOptions = ['off', 'clean'] as const satisfies readonly TOcrPreprocessingMode[];

const ocrSupersessionPolicies = ['replace-all', 'replace-evb', 'missing-only'] as const satisfies readonly TOcrTextSupersessionPolicy[];
const ocrPageSegmentationOptions = [
    { value: OCR_PAGE_SEGMENTATION_AUTOMATIC_VALUE, name: 'auto' },
    { value: '6', name: 'singleBlock' },
    { value: '11', name: 'sparseText' },
] as const satisfies ReadonlyArray<{ readonly value: string; readonly name: string }>;

interface IProps {
    /** The document's OCR run: it outlives this popup and the view showing it. */
    presenter: TOcrPopupPresenter;
    documentTitle: string;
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

const view = props.presenter.createViewState({
    disabled: () => props.disabled ?? false,
    externalError: () => props.externalError,
    open: () => props.open,
    setOpen: (value) => emit('update:open', value),
});

const {
    progress,
    progressPercent,
    showCustomRange,
    isCopyingLogs,
    copyLogsTooltip,
    progressStatusText,
    applyingStatusText,
    languageSearchQueryModel,
    languageInventoryState,
    languageDownloadCount,
    hasSelectedLanguageDownload,
    hasLanguageDownloadFailure,
    pageRangeModel,
    customRangeModel,
    customRangeInvalid,
    preprocessingModeModel,
    supersessionPolicyModel,
    selectedLanguagesModel,
    pageSegmentationModeSelectValue,
    qualityProfileModel,
    editorPage,
    openEditor,
    closeEditor,
    resetOptions,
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
} = view;

function handleExportDocx() {
    emit('export-docx', getExportLanguages());
    isOpen.value = false;
}

const isConfiguring = computed(() => viewState.value === 'configure' || viewState.value === 'error');
const dialogTitle = computed(() =>
    editorPage.value === 'languages'
        ? t('ocr.recognitionLanguages')
        : editorPage.value === 'options'
          ? t('ocr.recognitionOptions')
          : t('ocr.runTitle'),
);
const startLabel = computed(() =>
    hasSelectedLanguageDownload.value ? t('ocr.languagePicker.downloadAndStart') : t('ocr.languagePicker.startWithoutDownload'),
);
const languageSummary = useTemplateRef<HTMLButtonElement>('languageSummary');
const optionsSummary = useTemplateRef<HTMLButtonElement>('optionsSummary');
const languagePicker = useTemplateRef('languagePicker');
const options = useTemplateRef<HTMLElement>('options');
const rangeInput = useTemplateRef<{ inputRef: HTMLInputElement | null }>('rangeInput');
const rangeErrorId = useId();
const rangeError = computed(() => customRangeInvalid.value && customRangeModel.value.length > 0);

function focusCustomRange(event: Event) {
    if (showCustomRange.value && rangeInput.value?.inputRef) {
        event.preventDefault();
        rangeInput.value.inputRef.focus();
    }
}

const selectedLanguageSummary = computed(() => {
    const labels = selectedLanguagesModel.value.map((code) => t(OCR_LANGUAGE_NAME_KEYS[code], undefined));
    return labels.length > 2 ? `${labels[0]} + ${labels.length - 1}` : labels.join(', ');
});

watch(
    editorPage,
    (page, previous) => {
        if (!isOpen.value || !isConfiguring.value) {
            return;
        }
        if (!page) {
            (previous === 'languages' ? languageSummary : optionsSummary).value?.focus();
        } else if (page === 'options') {
            options.value?.querySelector<HTMLElement>('[role="combobox"]')?.focus();
        } else if (!isTouchControls.value) {
            languagePicker.value?.focusSearch();
        }
    },
    { flush: 'post' },
);

function dismissEditor() {
    if (languageSearchQueryModel.value) {
        languageSearchQueryModel.value = '';
        languagePicker.value?.focusSearch();
    } else {
        closeEditor();
    }
}
useBackDismissal(() => editorPage.value !== null, dismissEditor);

function handleEscape(event: KeyboardEvent) {
    if (editorPage.value) {
        event.preventDefault();
        dismissEditor();
    }
}

function updateDialogOpen(open: boolean) {
    if (!open && editorPage.value) {
        closeEditor();
    } else {
        isOpen.value = open;
    }
}

const pageRangeOptions = computed<Array<{ value: TOcrPageRange; label: string }>>(() => [
    { value: 'all', label: t('ocr.allPages', { count: props.totalPages }) },
    { value: 'current', label: t('ocr.currentPage', { page: props.currentPage }) },
    { value: 'custom', label: t('ocr.customRange') },
]);
const supersessionPolicyItems = computed(() =>
    ocrSupersessionPolicies.map((value) => ({
        value,
        label: t(`ocr.supersession.options.${value}`, undefined),
        help: t(`ocr.supersession.help.${value}`, undefined),
    })),
);
const qualityProfileItems = computed(() =>
    ocrQualityProfileOptions.map((value) => ({
        value,
        label: t(`ocr.qualityProfile.options.${value}`, undefined),
        help: t(`ocr.qualityProfile.help.${value}`, undefined),
    })),
);
const preprocessingModeItems = computed(() =>
    ocrPreprocessingModeOptions.map((value) => ({
        value,
        label: t(`ocr.preprocessing.options.${value}`, undefined),
        help: t(`ocr.preprocessing.help.${value}`, undefined),
    })),
);
const pageSegmentationItems = computed(() =>
    ocrPageSegmentationOptions.map(({ value, name }) => ({
        value,
        label: t(`ocr.pageSegmentation.options.${name}`, undefined),
        help: t(`ocr.pageSegmentation.help.${name}`, undefined),
    })),
);
const recognitionSummary = computed(() =>
    [
        qualityProfileItems.value.find((item) => item.value === qualityProfileModel.value)?.label,
        preprocessingModeItems.value.find((item) => item.value !== 'off' && item.value === preprocessingModeModel.value)?.label,
        pageSegmentationItems.value.find(
            (item) => item.value !== OCR_PAGE_SEGMENTATION_AUTOMATIC_VALUE && item.value === pageSegmentationModeSelectValue.value,
        )?.label,
    ]
        .filter(Boolean)
        .join(' · '),
);
</script>

<style scoped>
:global(.ocr-dialog-content) {
    container: ocr-dialog / inline-size;
}

:global(.ocr-dialog-content.app-modal--floating) {
    max-width: var(--app-ocr-dialog-max-width);
    border-radius: var(--app-radius-surface);
}

:global(.ocr-dialog-content .ocr-dialog-header) {
    scrollbar-gutter: auto;
    border-block-end: 0;
}

:global(.ocr-dialog-content.app-modal--floating .ocr-dialog-header) {
    padding: var(--app-space-15xl) var(--app-space-16xl) var(--app-space-12xl);
    align-items: flex-start;
    gap: var(--app-space-6xl);
    flex: none;
}

:global(.ocr-dialog-content.app-modal--floating .ocr-dialog-close) {
    position: static;
    margin-inline: auto calc(-1 * var(--app-space-lg));
    flex: none;
}

.ocr-document {
    display: block;
    text-overflow: ellipsis;
    overflow: hidden;
    white-space: nowrap;
    font-size: var(--app-text-size-kicker);
    color: var(--app-text-muted);
}

:global(.ocr-dialog-body) {
    min-height: 0;
    display: flex;
    flex-direction: column;
    padding: 0 var(--app-space-16xl) var(--app-space-3xl);
    scrollbar-gutter: auto;
}

:global(.ocr-dialog-footer) {
    scrollbar-gutter: auto;
    min-block-size: calc(var(--app-control-height-md) + 2 * var(--app-space-12xl));
    padding: var(--app-space-12xl) var(--app-space-16xl) var(--app-space-15xl);
    justify-content: flex-end;
    gap: var(--app-space-3xl);
}

:global(.ocr-dialog-footer button) {
    min-block-size: var(--app-control-height-md);
    justify-content: center;
    padding-inline: var(--app-space-10xl);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-semibold);
}

.ocr-body {
    display: flex;
    flex: 1 1 auto;
    flex-direction: column;
    gap: var(--app-space-12xl);
    min-height: 0;
}

.ocr-settings {
    min-height: 0;
    overflow-y: auto;
    overscroll-behavior: contain;
}

.ocr-link {
    display: flex;
    align-items: center;
    justify-content: space-between;
    min-block-size: var(--app-compact-list-row-height);
    inline-size: 100%;
    gap: var(--app-space-6xl);
    border-block-start: var(--app-hairline-height) solid var(--app-border);
    padding-block: var(--app-space-3xl);
    color: var(--app-text-highlighted);
    text-align: start;
    font-size: var(--app-text-size-body);
    overflow-wrap: anywhere;
}

.ocr-link strong {
    font-weight: var(--app-font-weight-semibold);
}

.ocr-link:hover {
    background: var(--app-chrome-subtle-hover);
}

.ocr-link:focus-visible {
    outline: var(--app-drop-indicator-height) solid var(--app-primary);
    outline-offset: calc(-1 * var(--app-drop-indicator-height));
}

.ocr-value {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    text-align: end;
    gap: var(--app-space-9xl);
    min-inline-size: 0;
    max-inline-size: 69%;
}

.recognition-toggle .ocr-value {
    font-size: var(--app-text-size-body-sm);
    color: var(--app-text-muted);
}

.ocr-value :deep(svg),
.ocr-download :deep(svg) {
    flex: none;
    inline-size: var(--app-icon-size-sm);
    block-size: var(--app-icon-size-sm);
    color: var(--app-text-muted);
}

.ocr-download {
    display: flex;
    align-items: center;
    flex: 1 1 0;
    min-inline-size: 0;
    gap: var(--app-space-lg);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    overflow-wrap: anywhere;
}

.ocr-done {
    margin-inline-start: auto;
}

/* The initial inventory lookup must not move an enabled action underneath Cancel. */
.ocr-start {
    display: inline-grid;
    grid-template-columns: minmax(0, max-content);
    justify-items: center;
    max-inline-size: 100%;
    text-align: center;
    overflow-wrap: anywhere;
}

.ocr-start::before,
.ocr-start > span {
    grid-area: 1 / 1;
}

.ocr-start::before {
    content: attr(data-download-label);
    visibility: hidden;
}

.custom-range {
    margin-block-end: var(--app-space-9xl);
}

.custom-input {
    --app-input-min-height: var(--app-control-height-md);
    --app-input-font-size: var(--app-text-size-body);

    width: 100%;
    font-variant-numeric: tabular-nums;
}

.error-icon {
    flex-shrink: 0;
    width: var(--app-control-icon-sm);
    height: var(--app-control-icon-sm);
    margin-top: var(--app-space-3xs);
}

.error {
    padding-block: var(--app-space-3xl);
}

@container ocr-dialog (width <= 27rem) {
    .ocr-download {
        flex-basis: 100%;
    }

    :global(.app-modal.ocr-dialog-content.app-task-page .ocr-dialog-footer > .ocr-start) {
        flex-basis: 60%;
    }

    .ocr-value {
        gap: var(--app-space-sm);
        max-inline-size: 64%;
    }

    .ocr-link {
        font-size: var(--app-text-size-body-sm);
    }
}

:global(.ocr-dialog-content.app-task-page .ocr-dialog-body) {
    padding-inline: var(--app-compact-page-inset);
}

:global(.ocr-dialog-content.app-task-page .app-modal__wrapper:has(.ocr-document)) {
    margin-block: var(--app-space-3xl);
}

@media (width <= 40rem), (pointer: coarse) {
    .custom-input {
        --app-input-min-height: var(--app-compact-touch-target);
    }

    .copy-logs {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
        justify-content: center;
    }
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
</style>
