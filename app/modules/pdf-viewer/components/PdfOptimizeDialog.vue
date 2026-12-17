<template>
    <AppModal
        v-model:open="open"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
        :title="t('optimizePdf.title')"
        content-class="optimize-dialog"
        :dismissible="!isSaving"
        :close="!isSaving"
    >
        <template #description>
            <span class="app-visually-hidden">
                {{ t('optimizePdf.dialogDescription') }}
            </span>
        </template>

        <template #body>
            <div
                class="optimize-dialog-body"
                data-testid="optimize-pdf-dialog"
            >
                <span
                    class="app-visually-hidden"
                    role="status"
                    aria-live="polite"
                    aria-atomic="true"
                    >{{ progressAnnouncement }}</span
                >
                <div
                    class="optimize-summary"
                    data-testid="optimize-pdf-summary"
                >
                    <div class="optimize-summary-header">
                        <span class="app-inspector-title optimize-summary-name">{{ fileName }}</span>
                        <span
                            v-if="inspection.data"
                            class="app-inspector-note optimize-summary-meta"
                        >
                            {{ documentFacts }}
                        </span>
                    </div>
                    <span
                        v-if="compositionSummary || inspection.status === 'loading'"
                        class="app-inspector-note optimize-summary-composition"
                        data-testid="optimize-pdf-composition"
                    >
                        <AppIcon
                            v-if="inspection.status === 'loading'"
                            name="i-ph-circle-notch"
                            class="optimize-summary-icon app-spin"
                            aria-hidden="true"
                        />
                        {{ compositionSummary }}
                        <AppBadge
                            v-if="inspection.data?.isPartial"
                            size="xs"
                            color="neutral"
                            variant="subtle"
                            :title="t('optimizePdf.summary.partialHint')"
                        >
                            {{ t('optimizePdf.summary.partial') }}
                        </AppBadge>
                    </span>
                </div>

                <AppAlert
                    v-if="inspection.status === 'ineligible'"
                    color="warning"
                    icon="i-ph-warning-circle"
                    :title="t('optimizePdf.ineligible.title')"
                    :description="ineligibleMessage"
                    data-testid="optimize-pdf-ineligible"
                />

                <AppAlert
                    v-else-if="pdfaLevel && !candidate"
                    color="warning"
                    icon="i-ph-warning-circle"
                    :title="t('optimizePdf.pdfa.title', { level: pdfaLevel })"
                    data-testid="optimize-pdf-pdfa-warning"
                >
                    <template #description>
                        <div class="optimize-pdfa-description">
                            <p class="optimize-pdfa-copy">
                                {{ t('optimizePdf.pdfa.description', { level: pdfaLevel }) }}
                            </p>
                            <AppCheckbox
                                :model-value="allowRemovePdfa"
                                size="sm"
                                :label="t('optimizePdf.pdfa.acceptLabel')"
                                :disabled="isRunning || isSaving"
                                data-testid="optimize-pdf-accept-remove-pdfa"
                                @update:model-value="allowRemovePdfa = $event === true"
                            />
                        </div>
                    </template>
                </AppAlert>

                <p
                    v-if="hasUnsavedChanges && !candidate && !isIneligible"
                    class="app-inspector-note optimize-dirty-note"
                    data-testid="optimize-pdf-dirty-note"
                >
                    <AppIcon
                        name="i-ph-info"
                        class="optimize-summary-icon"
                        aria-hidden="true"
                    />
                    {{ t('optimizePdf.dirtyNote') }}
                </p>

                <div
                    v-if="candidate"
                    class="optimize-ready"
                    data-testid="optimize-pdf-ready"
                >
                    <div class="optimize-ready-summary">
                        <div class="app-inspector-title optimize-ready-heading">
                            <AppIcon
                                name="i-ph-check-circle"
                                class="optimize-ready-icon"
                                aria-hidden="true"
                            />
                            <span>{{ t('optimizePdf.ready.title') }}</span>
                        </div>
                        <div
                            v-if="readySizes"
                            class="optimize-ready-sizes"
                            data-testid="optimize-pdf-ready-sizes"
                        >
                            <span class="optimize-ready-size-values">
                                {{ t('optimizePdf.ready.sizes', readySizes) }}
                            </span>
                            <AppBadge
                                color="success"
                                variant="subtle"
                            >
                                {{ t('optimizePdf.ready.reduction', { percent: readySizes.percent }) }}
                            </AppBadge>
                        </div>
                        <div
                            v-if="diagnosticChips.length > 0"
                            class="optimize-ready-chips"
                            data-testid="optimize-pdf-diagnostics"
                        >
                            <AppBadge
                                v-for="chip in diagnosticChips"
                                :key="chip.id"
                                size="xs"
                                color="neutral"
                                variant="subtle"
                            >
                                {{ chip.label }}
                            </AppBadge>
                        </div>
                        <p class="app-inspector-note optimize-ready-note">
                            {{ t('optimizePdf.ready.switchNote') }}
                        </p>
                    </div>

                    <AppAlert
                        v-if="minimalLossySavings"
                        color="info"
                        icon="i-ph-info"
                        :title="t('optimizePdf.ready.minimalLossyTitle')"
                        :description="t('optimizePdf.ready.minimalLossyMessage')"
                        data-testid="optimize-pdf-minimal-savings"
                    >
                        <template
                            v-if="nextStrongerPreset"
                            #actions
                        >
                            <AppButton
                                size="xs"
                                color="neutral"
                                variant="outline"
                                :label="t('optimizePdf.ready.tryPreset', { preset: t(`optimizePdf.presets.${nextStrongerPreset}.label`) })"
                                :disabled="isRunning || isSaving"
                                data-testid="optimize-pdf-try-stronger"
                                @click="switchAndRunPreset(nextStrongerPreset)"
                            />
                        </template>
                    </AppAlert>

                    <div
                        class="optimize-compare-bar"
                        data-testid="optimize-pdf-compare-presets"
                    >
                        <span class="app-inspector-note optimize-compare-label">{{ t('optimizePdf.ready.comparePresets') }}</span>
                        <div
                            class="app-segmented optimize-compare-strip"
                            role="group"
                            :aria-label="t('optimizePdf.ready.comparePresets')"
                        >
                            <button
                                v-for="option in comparePresetOptions"
                                :key="option.value"
                                type="button"
                                class="app-segmented-option optimize-compare-action"
                                :class="{ 'is-current': candidate.preset === option.value }"
                                :aria-current="candidate.preset === option.value ? 'true' : undefined"
                                :disabled="isRunning || isSaving"
                                :data-testid="`optimize-pdf-switch-${option.value}`"
                                @click="switchAndRunPreset(option.value)"
                            >
                                <span class="optimize-compare-action-label">{{ option.label }}</span>
                                <span
                                    v-if="presetReductionLabel(option.value)"
                                    class="optimize-preset-result-tag"
                                >
                                    {{ presetReductionLabel(option.value) }}
                                </span>
                            </button>
                        </div>
                    </div>

                    <AppCollapsible
                        v-if="previewPageNumbers.length > 0"
                        v-model:open="inspectSampleOpen"
                        class="optimize-collapsible"
                    >
                        <template #default="{ open: isInspectOpen }">
                            <button
                                type="button"
                                class="app-disclosure optimize-toggle"
                                :aria-expanded="isInspectOpen ? 'true' : 'false'"
                                data-testid="optimize-pdf-inspect-toggle"
                            >
                                <AppIcon
                                    :name="isInspectOpen ? 'i-ph-caret-down' : 'i-ph-caret-right'"
                                    class="optimize-toggle-icon"
                                    aria-hidden="true"
                                />
                                <span>{{ t('optimizePdf.ready.inspectSample') }}</span>
                            </button>
                        </template>
                        <template #content>
                            <div class="optimize-section-content">
                                <PdfOptimizePreviewCompare
                                    :key="candidate.candidateId"
                                    :page-numbers="previewPageNumbers"
                                    :load="loadPreview"
                                />
                            </div>
                        </template>
                    </AppCollapsible>
                </div>

                <template v-else-if="!isIneligible">
                    <AppRadioGroup
                        v-model="presetSelection"
                        class="optimize-presets"
                        :legend="t('optimizePdf.presetLabel')"
                        :items="presetOptions"
                        variant="table"
                        size="sm"
                        legend-class="app-inspector-note optimize-presets-legend"
                        :disabled="isRunning"
                        data-testid="optimize-pdf-presets"
                    >
                        <template #label="{ item }">
                            <span class="optimize-preset-label">
                                {{ item.label }}
                                <AppBadge
                                    v-if="item.value === recommendedPreset"
                                    size="xs"
                                    color="primary"
                                    variant="subtle"
                                    class="optimize-preset-badge"
                                    data-testid="optimize-pdf-recommended"
                                >
                                    {{ t('optimizePdf.recommended') }}
                                </AppBadge>
                            </span>
                        </template>
                        <template #description="{ item }">
                            <span class="optimize-preset-description">{{ item.description }}</span>
                        </template>
                    </AppRadioGroup>

                    <p class="app-inspector-note optimize-guarantee">
                        <AppIcon
                            name="i-ph-check"
                            class="optimize-summary-icon"
                            aria-hidden="true"
                        />
                        {{ t('optimizePdf.guarantee') }}
                    </p>

                    <AppCollapsible
                        v-model:open="customOpen"
                        :unmount-on-hide="false"
                        class="optimize-collapsible"
                    >
                        <template #default="{ open: isCustomOpen }">
                            <button
                                type="button"
                                class="app-disclosure optimize-toggle"
                                :aria-expanded="isCustomOpen ? 'true' : 'false'"
                                :disabled="isRunning"
                                data-testid="optimize-pdf-custom-toggle"
                            >
                                <AppIcon
                                    :name="isCustomOpen ? 'i-ph-caret-down' : 'i-ph-caret-right'"
                                    class="optimize-toggle-icon"
                                    aria-hidden="true"
                                />
                                <span>{{ t('optimizePdf.custom.toggle') }}</span>
                                <AppBadge
                                    v-if="preset === 'custom'"
                                    size="xs"
                                    color="neutral"
                                    variant="subtle"
                                    data-testid="optimize-pdf-custom-badge"
                                >
                                    {{ t('optimizePdf.custom.badge') }}
                                </AppBadge>
                            </button>
                        </template>

                        <template #content>
                            <div
                                class="optimize-section-content optimize-custom-settings"
                                data-testid="optimize-pdf-custom-settings"
                            >
                                <div
                                    v-for="group in choiceGroups"
                                    :key="group.id"
                                    class="app-inspector-row optimize-inspector-row"
                                >
                                    <span class="optimize-row-label">{{ group.label }}</span>
                                    <div class="optimize-row-control">
                                        <AppSegmentedControl
                                            class="optimize-segmented"
                                            :class="`optimize-segmented--${group.density}`"
                                            :model-value="group.modelValue"
                                            :items="group.items"
                                            :group-label="group.label"
                                            :disabled="isRunning || group.disabled"
                                            @update:model-value="group.onSelect"
                                        />
                                        <AppInputNumber
                                            v-if="group.id === 'dpi' && dpiChoice === 'custom'"
                                            :model-value="settings.maxDpi ?? DEFAULT_CUSTOM_DPI"
                                            :min="PDF_OPTIMIZE_DPI_BOUNDS.min"
                                            :max="PDF_OPTIMIZE_DPI_BOUNDS.max"
                                            :step="1"
                                            size="xs"
                                            class="optimize-dpi-input"
                                            :disabled="isRunning || isLosslessMode"
                                            :aria-label="t('optimizePdf.custom.customDpiInput')"
                                            data-testid="optimize-pdf-dpi-input"
                                            @update:model-value="updateCustomDpi"
                                        />
                                        <p
                                            v-if="group.caption"
                                            class="app-inspector-note optimize-row-caption"
                                        >
                                            {{ group.caption }}
                                        </p>
                                    </div>
                                </div>

                                <div class="app-inspector-row optimize-inspector-row optimize-inspector-row--centered">
                                    <span class="optimize-row-label">{{ t('optimizePdf.custom.quality') }}</span>
                                    <div class="optimize-quality-control">
                                        <AppSlider
                                            class="optimize-quality-slider"
                                            :min="PDF_OPTIMIZE_QUALITY_BOUNDS.min"
                                            :max="PDF_OPTIMIZE_QUALITY_BOUNDS.max"
                                            :step="1"
                                            :model-value="settings.jpegQuality"
                                            :disabled="isRunning || isQualityDisabled"
                                            :aria-label="t('optimizePdf.custom.quality')"
                                            data-testid="optimize-pdf-quality"
                                            @update:model-value="updateQuality"
                                        />
                                        <span
                                            class="optimize-quality-value"
                                            :class="{ 'is-disabled': isRunning || isQualityDisabled }"
                                            data-testid="optimize-pdf-quality-value"
                                        >
                                            {{ settings.jpegQuality }}
                                        </span>
                                    </div>
                                </div>

                                <PdfOptimizePreviewCompare
                                    v-if="draft && !isRunning && !isSaving"
                                    :draft="draft"
                                    :draft-uses-saved-revision="hasUnsavedChanges"
                                    data-testid="optimize-pdf-draft"
                                />

                                <div class="app-inspector-row optimize-inspector-row">
                                    <span class="optimize-row-label">{{ t('optimizePdf.custom.advanced') }}</span>
                                    <div class="optimize-advanced-list">
                                        <AppCheckbox
                                            v-for="option in advancedOptions"
                                            :key="option.key"
                                            size="sm"
                                            :model-value="settings[option.key]"
                                            :label="option.label"
                                            :disabled="isRunning || option.disabled"
                                            :data-testid="`optimize-pdf-${option.key}`"
                                            @update:model-value="updateSetting(option.key, $event === true)"
                                        />
                                    </div>
                                </div>
                            </div>
                        </template>
                    </AppCollapsible>

                    <div
                        v-if="isRunning"
                        class="optimize-progress"
                        data-testid="optimize-pdf-progress"
                    >
                        <div
                            class="app-inspector-note optimize-progress-header"
                            aria-hidden="true"
                        >
                            <span>
                                {{ progressStatus }}
                                <span
                                    v-if="phaseClock"
                                    class="optimize-numeric"
                                    >{{ phaseClock }}</span
                                >
                            </span>
                            <span class="optimize-numeric">{{ progressPercentLabel }}</span>
                        </div>
                        <AppProgressBar
                            :value="progressPercent"
                            :aria-label="t('optimizePdf.title')"
                        />
                        <p
                            v-if="isInstalledAndroidApp()"
                            class="app-inspector-note"
                        >
                            {{ t('androidShell.foregroundJobHint') }}
                        </p>
                    </div>
                </template>

                <AppAlert
                    v-if="visibleNotice"
                    :color="visibleNotice.kind === 'notSmaller' ? 'info' : 'warning'"
                    :icon="visibleNotice.kind === 'notSmaller' ? 'i-ph-info' : 'i-ph-warning-circle'"
                    :title="visibleNotice.title"
                    :description="visibleNotice.message"
                    data-testid="optimize-pdf-notice"
                >
                    <template
                        v-if="noticeAction"
                        #actions
                    >
                        <AppButton
                            size="xs"
                            color="neutral"
                            variant="outline"
                            :label="noticeAction.label"
                            :disabled="isRunning"
                            data-testid="optimize-pdf-notice-action"
                            @click="applySuggestion(noticeAction.suggestion)"
                        />
                    </template>
                </AppAlert>
            </div>
        </template>

        <template #footer>
            <template v-if="candidate">
                <AppButton
                    :class="isCompactViewport ? 'app-compact-action' : undefined"
                    color="neutral"
                    variant="outline"
                    icon="i-ph-sliders-horizontal"
                    :label="t('optimizePdf.adjustAction')"
                    :disabled="isSaving"
                    data-testid="optimize-pdf-adjust"
                    @click="emit('adjust')"
                />
                <AppButton
                    color="primary"
                    :class="isCompactViewport ? 'app-compact-action' : undefined"
                    icon="i-ph-floppy-disk"
                    :label="t('optimizePdf.saveCopyAction')"
                    :loading="isSaving"
                    :disabled="isSaving"
                    data-testid="optimize-pdf-save-copy"
                    @click="handleSaveCopy"
                />
            </template>
            <template v-else-if="isRunning">
                <AppButton
                    :class="isCompactViewport ? 'app-compact-action' : undefined"
                    color="neutral"
                    variant="outline"
                    :label="isCancelling ? t('optimizePdf.cancelling') : t('common.cancel')"
                    :disabled="isCancelling"
                    data-testid="optimize-pdf-cancel"
                    @click="emit('cancel')"
                />
                <AppButton
                    :class="isCompactViewport ? 'app-compact-action' : undefined"
                    color="neutral"
                    variant="outline"
                    :label="t('common.hide')"
                    data-testid="optimize-pdf-hide"
                    @click="emit('hide')"
                />
            </template>
            <template v-else>
                <AppButton
                    color="neutral"
                    variant="outline"
                    :label="t('common.close')"
                    v-if="!isCompactViewport"
                    data-testid="optimize-pdf-close"
                    @click="open = false"
                />
                <AppButton
                    color="primary"
                    :class="isCompactViewport ? 'app-compact-action' : undefined"
                    class="optimize-submit"
                    :disabled="isIneligible || needsPdfaConsent || inspection.status === 'loading'"
                    data-testid="optimize-pdf-submit"
                    @click="handleSubmit"
                >
                    <span class="optimize-submit-content">
                        <AppIcon
                            name="i-ph-gauge"
                            class="optimize-submit-icon"
                            aria-hidden="true"
                        />
                        <span>{{ t('optimizePdf.optimizeAction') }}</span>
                    </span>
                </AppButton>
            </template>
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import { useBackDismissal } from '@app/composables/androidBackStack';
import { assertNever } from '@contracts/assertNever';
import AppProgressBar from '@app/components/AppProgressBar.vue';
import AppSegmentedControl from '@app/components/AppSegmentedControl.vue';
import AppSlider from '@app/components/AppSlider.vue';
import type { IPdfOptimizeDraft, TPdfOptimizeDraftOptions } from '@app/types/pdfOptimizeDraft';
import PdfOptimizePreviewCompare from '@app/modules/pdf-viewer/components/PdfOptimizePreviewCompare.vue';
import { useStageElapsedClock } from '@app/composables/useStageElapsedClock';
import { formatBytes } from '@app/utils/formatters';
import { isInstalledAndroidApp } from '@app/utils/platform';
import {
    PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS,
    type IPdfOptimizeCandidateResult,
    type IPdfOptimizeInspection,
    type IPdfOptimizeOptions,
    type IPdfOptimizePreviewPair,
    type IPdfOptimizeProgress,
    type IPdfOptimizeSettings,
    type TPdfOptimizeColorMode,
    type TPdfOptimizePreset,
    type TPdfOptimizeScope,
} from '@contracts/electronApiDocuments';
import {
    PDF_OPTIMIZE_DPI_BOUNDS,
    PDF_OPTIMIZE_PRESET_SETTINGS,
    PDF_OPTIMIZE_QUALITY_BOUNDS,
    recommendPdfOptimizePreset,
    resolvePdfOptimizeSettings,
} from '@pdf-core/pdfOptimization';
import { isEqual, range } from 'es-toolkit';

type TNamedPreset = Exclude<TPdfOptimizePreset, 'custom'>;
type TDpiChoice = 'original' | 300 | 200 | 150 | 'custom';
type TBooleanSetting = 'recompressFlateImages' | 'losslessImageOptimization' | 'stripThumbnails' | 'linearize';

interface IOptimizeDialogNotice {
    kind: 'notSmaller' | 'invalid' | 'documentChanged' | 'failed';
    title: string;
    message: string;
    suggestion: 'switchToHighQuality' | 'disableLinearize' | 'openCustom' | null;
    options: IPdfOptimizeOptions | null;
}

interface IChoiceSegmentedItem {
    value: string;
    label: string;
    attrs: Record<string, string>;
}

interface IChoiceGroup {
    id: 'mode' | 'dpi' | 'scale' | 'color' | 'scope';
    label: string;
    caption?: string;
    disabled: boolean;
    modelValue: string;
    density: 'compact' | 'fluid' | 'wide';
    items: readonly IChoiceSegmentedItem[];
    onSelect: (value: string) => void;
}

const open = defineModel<boolean>('open', { required: true });
const { isCompactViewport } = useCompactViewport();
useBackDismissal(
    () => open.value && isCompactViewport.value,
    () => {
        if (!isSaving) {
            open.value = false;
        }
    },
);

const {
    session,
    fileName,
    hasUnsavedChanges,
    inspection,
    isRunning,
    isCancelling,
    isSaving,
    progress,
    notice,
    candidate,
    readySizes,
    loadPreview,
    draft,
} = defineProps<{
    /** Changes when a new Optimize session starts; hiding and revealing the dialog keeps the session's choices. */
    session: number;
    fileName: string | null;
    hasUnsavedChanges: boolean;
    inspection: {
        status: 'idle' | 'loading' | 'ready' | 'ineligible' | 'error';
        data: IPdfOptimizeInspection | null;
        ineligibleReason: 'signed' | 'encrypted' | 'xfa' | null;
        pdfaLevel?: string | null;
    };
    isRunning: boolean;
    isCancelling: boolean;
    isSaving: boolean;
    progress: IPdfOptimizeProgress | null;
    /** Why the last run made no copy, and what may work instead. */
    notice: IOptimizeDialogNotice | null;
    /** A ready optimized copy, waiting to be saved. */
    candidate: Extract<IPdfOptimizeCandidateResult, { outcome: 'ready' }> | null;
    readySizes: {
        original: string;
        optimized: string;
        percent: string;
    } | null;
    draft?: IPdfOptimizeDraft | null;
    loadPreview: (pageNumber: number) => Promise<IPdfOptimizePreviewPair | null>;
}>();

const emit = defineEmits<{
    draftOptions: [options: TPdfOptimizeDraftOptions | null];
    submit: [payload: IPdfOptimizeOptions];
    cancel: [];
    hide: [];
    adjust: [];
    saveCopy: [];
}>();
const { t, locale } = useTypedI18n();

const NAMED_PRESETS = [
    'lossless',
    'highQuality',
    'balancedScanned',
    'smallScanned',
    'blackAndWhite',
] as const satisfies readonly TNamedPreset[];
const DPI_PRESET_CHOICES = [300, 200, 150] as const;
const SCALE_PRESET_CHOICES = [1, 0.75, 0.5] as const;
const DEFAULT_CUSTOM_DPI = 300;
/** The sample-page picker lists at most this many pages. */
const MAX_PREVIEW_PAGES = 500;

const draftRequested = ref(false);
const preset = ref<TPdfOptimizePreset>('lossless');
const settings = shallowRef<IPdfOptimizeSettings>({ ...PDF_OPTIMIZE_PRESET_SETTINGS.lossless });
let userSelectedPreset = false;
const customDpiChosen = ref(false);
const customOpen = ref(false);
const inspectSampleOpen = ref(false);
const allowRemovePdfa = ref(false);
const presetResults = shallowRef<Partial<Record<TNamedPreset, string>>>({});

// One width for the whole session, clamped to the viewport, so neither edge
// moves when a candidate arrives or a section opens; the comparison columns
// share it inside the scrolling body (see `.optimize-dialog`).
// Custom settings match no card, so none is selected.
const presetSelection = computed({
    get: () => preset.value,
    set: (value: TPdfOptimizePreset) => {
        if (value !== 'custom') {
            userSelectedPreset = true;
            applyPreset(value);
        }
    },
});
const comparePresetOptions = computed(() =>
    NAMED_PRESETS.map((value) => ({
        value,
        label: t(`optimizePdf.presets.${value}.label`),
    })),
);
const presetOptions = computed(() =>
    NAMED_PRESETS.map(
        (
            value,
        ): {
            value: TPdfOptimizePreset;
            label: string;
            description: string;
        } => ({
            value,
            label: t(`optimizePdf.presets.${value}.label`),
            description: t(`optimizePdf.presets.${value}.description`),
        }),
    ),
);
const recommendedPreset = computed<TNamedPreset | null>(() => {
    if (!inspection.data) {
        return null;
    }
    const recommended = recommendPdfOptimizePreset(inspection.data);
    return recommended === 'custom' ? null : recommended;
});
const isIneligible = computed(() => inspection.status === 'ineligible');
const pdfaLevel = computed(() => inspection.pdfaLevel ?? inspection.data?.pdfaLevel ?? null);
const needsPdfaConsent = computed(() => pdfaLevel.value !== null && !allowRemovePdfa.value);
const removePdfaOption = computed(() => (pdfaLevel.value !== null && allowRemovePdfa.value ? { removePdfa: true } : {}));
const isLosslessMode = computed(() => settings.value.mode === 'lossless');
const isQualityDisabled = computed(() => isLosslessMode.value || settings.value.colorMode === 'blackAndWhite');

function applyPreset(value: TNamedPreset) {
    preset.value = value;
    settings.value = { ...PDF_OPTIMIZE_PRESET_SETTINGS[value] };
    customDpiChosen.value = false;
}

function switchAndRunPreset(value: TNamedPreset) {
    if (isRunning || isSaving || isIneligible.value || needsPdfaConsent.value || candidate?.preset === value) {
        return;
    }
    userSelectedPreset = true;
    applyPreset(value);
    emit('submit', { preset: value, ...removePdfaOption.value });
}

function presetReductionLabel(value: TNamedPreset) {
    const percent = presetResults.value[value];
    return percent ? `-${percent}` : '';
}

const minimalLossySavings = computed(() => {
    if (!candidate) {
        return false;
    }
    const isCandidateLossy =
        candidate.preset === 'custom' ? settings.value.mode === 'lossy' : PDF_OPTIMIZE_PRESET_SETTINGS[candidate.preset].mode === 'lossy';
    if (!isCandidateLossy) {
        return false;
    }
    const diagnostics = candidate.diagnostics;
    const lossyWorkDone =
        (diagnostics?.replacedPages ?? 0) > 0 || (diagnostics?.recompressedImages ?? 0) > 0 || (diagnostics?.flateConvertedImages ?? 0) > 0;
    if (lossyWorkDone || candidate.originalBytes === null || candidate.optimizedBytes === null || candidate.originalBytes <= 0) {
        return false;
    }
    return candidate.optimizedBytes / candidate.originalBytes > 0.98;
});

const nextStrongerPreset = computed<TNamedPreset | null>(() => {
    if (inspection.data?.imageSummary.imageCount === 0) {
        return null;
    }
    const activePreset = candidate?.preset ?? preset.value;
    if (activePreset === 'highQuality') {
        return 'balancedScanned';
    }
    if (activePreset === 'balancedScanned') {
        return 'smallScanned';
    }
    return null;
});

function updateSetting<TKey extends keyof IPdfOptimizeSettings>(key: TKey, value: IPdfOptimizeSettings[TKey]) {
    userSelectedPreset = true;
    settings.value = {
        ...settings.value,
        [key]: value,
    };
    preset.value = 'custom';
}

function updateQuality(value: number | undefined) {
    if (typeof value === 'number' && Number.isFinite(value)) {
        updateSetting('jpegQuality', value);
        draftRequested.value = true;
    }
}

function updateCustomDpi(value: number | null | undefined) {
    if (typeof value === 'number' && Number.isFinite(value)) {
        updateSetting('maxDpi', Math.min(PDF_OPTIMIZE_DPI_BOUNDS.max, Math.max(PDF_OPTIMIZE_DPI_BOUNDS.min, Math.round(value))));
    }
}

const dpiChoice = computed<TDpiChoice>(() => {
    const maxDpi = settings.value.maxDpi;
    if (maxDpi === null) {
        return 'original';
    }
    if (customDpiChosen.value) {
        return 'custom';
    }
    return DPI_PRESET_CHOICES.find((choice) => choice === maxDpi) ?? 'custom';
});

function selectDpi(choice: TDpiChoice) {
    if (choice === 'custom') {
        customDpiChosen.value = true;
        updateSetting('maxDpi', settings.value.maxDpi ?? DEFAULT_CUSTOM_DPI);
        return;
    }
    customDpiChosen.value = false;
    updateSetting('maxDpi', choice === 'original' ? null : choice);
}

const choiceGroups = computed<IChoiceGroup[]>(() => {
    const current = settings.value;
    const lossless = isLosslessMode.value;
    const item = (groupId: IChoiceGroup['id'], value: string, label: string): IChoiceSegmentedItem => ({
        value,
        label,
        attrs: { 'data-testid': `optimize-pdf-${groupId}-${value}` },
    });
    const matchedScale = SCALE_PRESET_CHOICES.find((scale) => Math.abs(current.imageScale - scale) < 0.005);
    const scaleModelValue = matchedScale !== undefined ? String(Math.round(matchedScale * 100)) : '';
    const dpiModelValue = String(dpiChoice.value);

    return [
        {
            id: 'mode',
            label: t('optimizePdf.custom.compression'),
            disabled: false,
            modelValue: current.mode,
            density: 'compact',
            items: [
                item('mode', 'lossless', t('optimizePdf.custom.modeLossless')),
                item('mode', 'lossy', t('optimizePdf.custom.modeLossy')),
            ],
            onSelect: (value: string) => {
                if (value === current.mode) {
                    return;
                }
                if (value === 'lossless' || value === 'lossy') {
                    updateSetting('mode', value);
                }
            },
        },
        {
            id: 'dpi',
            label: t('optimizePdf.custom.maxDpi'),
            caption: t('optimizePdf.custom.dpiCaption'),
            disabled: lossless,
            modelValue: dpiModelValue,
            density: 'fluid',
            items: [
                item('dpi', 'original', t('optimizePdf.custom.keepOriginal')),
                ...DPI_PRESET_CHOICES.map((dpi) => item('dpi', String(dpi), t('optimizePdf.custom.dpiOption', { dpi }))),
                item('dpi', 'custom', t('optimizePdf.custom.customDpi')),
            ],
            onSelect: (value: string) => {
                if (value === dpiModelValue) {
                    return;
                }
                if (value === 'original' || value === 'custom') {
                    selectDpi(value);
                    return;
                }
                const parsed = Number(value);
                const matchedDpi = DPI_PRESET_CHOICES.find((choice) => choice === parsed);
                if (matchedDpi !== undefined) {
                    selectDpi(matchedDpi);
                }
            },
        },
        {
            id: 'scale',
            label: t('optimizePdf.custom.imageScale'),
            caption: t('optimizePdf.custom.scaleCaption'),
            disabled: lossless,
            modelValue: scaleModelValue,
            density: 'fluid',
            items: SCALE_PRESET_CHOICES.map((scale) => {
                const percent = Math.round(scale * 100);
                return item(
                    'scale',
                    String(percent),
                    scale === 1 ? t('optimizePdf.custom.scaleOriginal') : t('optimizePdf.custom.scaleOption', { percent }),
                );
            }),
            onSelect: (value: string) => {
                if (value === scaleModelValue) {
                    return;
                }
                const parsed = Number(value);
                const matched = SCALE_PRESET_CHOICES.find((scale) => Math.round(scale * 100) === parsed);
                if (matched !== undefined) {
                    updateSetting('imageScale', matched);
                }
            },
        },
        {
            id: 'color',
            label: t('optimizePdf.custom.color'),
            disabled: lossless,
            modelValue: current.colorMode,
            density: 'fluid',
            items: [
                item('color', 'original', t('optimizePdf.custom.colorOriginal')),
                item('color', 'grayscale', t('optimizePdf.custom.colorGrayscale')),
                item('color', 'blackAndWhite', t('optimizePdf.custom.colorBlackAndWhite')),
            ],
            onSelect: (value: string) => {
                if (value === current.colorMode) {
                    return;
                }
                const colorModes: readonly TPdfOptimizeColorMode[] = ['original', 'grayscale', 'blackAndWhite'];
                const matched = colorModes.find((mode) => mode === value);
                if (matched !== undefined) {
                    updateSetting('colorMode', matched);
                }
            },
        },
        {
            id: 'scope',
            label: t('optimizePdf.custom.scope'),
            disabled: lossless,
            modelValue: current.scope,
            density: 'wide',
            items: [
                item('scope', 'all', t('optimizePdf.custom.scopeAll')),
                item('scope', 'embeddedImagesOnly', t('optimizePdf.custom.scopeEmbeddedImagesOnly')),
            ],
            onSelect: (value: string) => {
                if (value === current.scope) {
                    return;
                }
                const scopes: readonly TPdfOptimizeScope[] = ['all', 'embeddedImagesOnly'];
                const matched = scopes.find((scopeValue) => scopeValue === value);
                if (matched !== undefined) {
                    updateSetting('scope', matched);
                }
            },
        },
    ];
});

const advancedOptions = computed(
    () =>
        [
            {
                key: 'recompressFlateImages',
                label: t('optimizePdf.custom.recompressFlateImages'),
                disabled: isLosslessMode.value,
            },
            {
                key: 'losslessImageOptimization',
                label: t('optimizePdf.custom.losslessImageOptimization'),
                disabled: false,
            },
            {
                key: 'stripThumbnails',
                label: t('optimizePdf.custom.stripThumbnails'),
                disabled: false,
            },
            {
                key: 'linearize',
                label: t('optimizePdf.custom.linearize'),
                disabled: false,
            },
        ] satisfies Array<{
            key: TBooleanSetting;
            label: string;
            disabled: boolean;
        }>,
);

const currentOptions = computed<IPdfOptimizeOptions>(() =>
    preset.value === 'custom'
        ? {
              preset: 'custom',
              settings: { ...settings.value },
              ...removePdfaOption.value,
          }
        : {
              preset: preset.value,
              ...removePdfaOption.value,
          },
);

const draftSettings = computed(() => resolvePdfOptimizeSettings(currentOptions.value));
const canDraft = computed(
    () =>
        open.value &&
        customOpen.value &&
        inspection.status === 'ready' &&
        !isRunning &&
        !isSaving &&
        !candidate &&
        !isQualityDisabled.value,
);

watch(
    [
        () => canDraft.value && draftRequested.value,
        () => draftSettings.value.jpegQuality,
        () => draftSettings.value.colorMode,
        () => draftSettings.value.maxDpi,
        () => draftSettings.value.imageScale,
    ],
    ([enabled, jpegQuality, colorMode, maxDpi, imageScale], [wasEnabled]) => {
        if (enabled) {
            emit('draftOptions', { jpegQuality, colorMode, maxDpi, imageScale });
        } else if (wasEnabled) {
            draftRequested.value = false;
            emit('draftOptions', null);
        }
    },
);

// A notice about other settings than the current ones would explain the wrong run.
const visibleNotice = computed(() =>
    notice && !isRunning && (notice.options === null || isEqual(notice.options, currentOptions.value)) ? notice : null,
);
const noticeAction = computed(() => {
    const suggestion = visibleNotice.value?.suggestion;
    if (!suggestion) {
        return null;
    }
    const labels = {
        switchToHighQuality: t('optimizePdf.notice.tryHighQuality'),
        disableLinearize: t('optimizePdf.notice.tryWithoutLinearize'),
        openCustom: t('optimizePdf.notice.customize'),
    };
    return {
        suggestion,
        label: labels[suggestion],
    };
});

function applySuggestion(suggestion: NonNullable<IOptimizeDialogNotice['suggestion']>) {
    switch (suggestion) {
        case 'switchToHighQuality':
            userSelectedPreset = true;
            applyPreset('highQuality');
            handleSubmit();
            return;
        case 'disableLinearize':
            updateSetting('linearize', false);
            handleSubmit();
            return;
        case 'openCustom':
            customOpen.value = true;
            return;
    }
}

const documentFacts = computed(() => {
    const data = inspection.data;
    if (!data) {
        return '';
    }
    return [
        formatBytes(data.fileBytes, {
            t,
            locale: locale.value,
        }),
        t('optimizePdf.summary.pages', { count: data.pageCount }),
    ].join(' · ');
});

const compositionSummary = computed(() => {
    switch (inspection.status) {
        case 'idle':
        case 'loading':
            return t('optimizePdf.summary.inspecting');
        case 'error':
            return t('optimizePdf.summary.inspectFailed');
        case 'ineligible':
            return '';
        case 'ready':
            break;
        default:
            assertNever(inspection.status);
    }
    const data = inspection.data;
    if (!data) {
        return '';
    }
    const { bytesBreakdown: bytes, imageSummary: images, pageSummary: pages } = data;
    if (images.imageCount === 0) {
        return t('optimizePdf.summary.noImages');
    }
    const imageBytes = bytes.jpegImages + bytes.flateOrRawImages + bytes.monochromeImages + bytes.otherImages;
    const totalBytes = imageBytes + bytes.fonts + bytes.contentStreams + bytes.thumbnails + bytes.other;
    const parts: string[] = [];
    if (totalBytes > 0) {
        parts.push(t('optimizePdf.summary.imageShare', { percent: Math.round((imageBytes / totalBytes) * 100) }));
    }
    if (images.medianDpi !== null) {
        parts.push(t('optimizePdf.summary.dpi', { dpi: Math.round(images.medianDpi) }));
    }
    const counts = [
        images.flateOrRawCount > 0 ? t('optimizePdf.summary.flateImages', { count: images.flateOrRawCount }) : null,
        images.jpegCount > 0 ? t('optimizePdf.summary.jpegImages', { count: images.jpegCount }) : null,
        images.monochromeCount > 0 ? t('optimizePdf.summary.monochromeImages', { count: images.monochromeCount }) : null,
    ].filter((part) => part !== null);
    if (counts.length > 0) {
        parts.push(counts.join(', '));
    }
    if (pages.scannedEligiblePages > 0) {
        parts.push(t('optimizePdf.summary.scannedPages', { count: pages.scannedEligiblePages }));
    }
    return parts.join(' · ');
});

const ineligibleMessage = computed(() => {
    switch (inspection.ineligibleReason) {
        case 'signed':
            return t('optimizePdf.ineligible.signed');
        case 'encrypted':
            return t('optimizePdf.ineligible.encrypted');
        case 'xfa':
            return t('optimizePdf.ineligible.xfa');
        case null:
            return '';
        default:
            return assertNever(inspection.ineligibleReason);
    }
});

const diagnosticChips = computed(() => {
    if (!candidate) {
        return [];
    }
    const diagnostics = candidate.diagnostics;
    const chips: Array<{ id: string; label: string }> = [];
    if (candidate.optimizedPages) {
        chips.push({ id: 'pagesOptimized', label: t('optimizePdf.ready.pagesOptimized', { count: candidate.optimizedPages }) });
    }
    if (pdfaLevel.value !== null) {
        chips.push({ id: 'pdfaRemoved', label: t('optimizePdf.ready.pdfaRemoved') });
    }
    if (!diagnostics) {
        return chips;
    }
    const lossless = diagnostics.losslessJpegStripped + diagnostics.losslessBilevelReencoded;
    if (diagnostics.recompressedImages > 0) {
        chips.push({
            id: 'imagesRecompressed',
            label: t('optimizePdf.ready.imagesRecompressed', { count: diagnostics.recompressedImages }),
        });
    }
    if (diagnostics.flateConvertedImages > 0) {
        chips.push({ id: 'flateConverted', label: t('optimizePdf.ready.flateConverted', { count: diagnostics.flateConvertedImages }) });
    }
    if (lossless > 0) {
        chips.push({ id: 'losslessOptimized', label: t('optimizePdf.ready.losslessOptimized', { count: lossless }) });
    }
    if (diagnostics.thumbnailsStripped > 0) {
        chips.push({ id: 'thumbnailsRemoved', label: t('optimizePdf.ready.thumbnailsRemoved', { count: diagnostics.thumbnailsStripped }) });
    }
    if (diagnostics.linearizeRequested) {
        chips.push({ id: 'linearized', label: t('optimizePdf.ready.linearized') });
    }
    return chips;
});

// Put the document's content-rich sample page first when it is previewable,
// followed by the remaining changed pages.
const previewPageNumbers = computed(() => {
    if (!candidate) {
        return [];
    }
    const pageCount = candidate.pageCount ?? inspection.data?.pageCount ?? 0;
    const changed = candidate.diagnostics?.changedPageNumbers ?? [];
    const basePages =
        changed.length > 0
            ? changed
            : pageCount <= 0
              ? []
              : candidate.optimizedPages
                ? range(1, Math.min(pageCount, MAX_PREVIEW_PAGES) + 1)
                : [1];
    if (basePages.length === 0) {
        return [];
    }
    const sample = inspection.data?.samplePageNumber ?? null;
    const sampleValid = sample !== null && sample >= 1 && (pageCount <= 0 || sample <= pageCount);
    const changedCapped = changed.length >= PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS;
    if (sampleValid && (basePages.includes(sample) || changedCapped)) {
        return [sample, ...basePages.filter((page) => page !== sample)];
    }
    return basePages;
});

function syncCandidateState(next: Extract<IPdfOptimizeCandidateResult, { outcome: 'ready' }> | null) {
    if (!next) {
        inspectSampleOpen.value = false;
        return;
    }
    if (next.preset !== 'custom' && readySizes) {
        presetResults.value = {
            ...presetResults.value,
            [next.preset]: readySizes.percent,
        };
    }
    const diagnostics = next.diagnostics;
    const lossyChanged =
        next.preset !== 'lossless' &&
        ((diagnostics?.replacedPages ?? 0) > 0 ||
            (diagnostics?.recompressedImages ?? 0) > 0 ||
            (diagnostics?.flateConvertedImages ?? 0) > 0);
    inspectSampleOpen.value = lossyChanged && previewPageNumbers.value.length > 0;
}

watch(
    () => session,
    () => {
        userSelectedPreset = false;
        allowRemovePdfa.value = false;
        presetResults.value = {};
        applyPreset(recommendedPreset.value ?? 'lossless');
        customOpen.value = false;
        syncCandidateState(candidate);
    },
);
watch(
    recommendedPreset,
    (recommended) => {
        if (open.value && recommended && !userSelectedPreset && !candidate && !isRunning) {
            applyPreset(recommended);
        }
    },
    { immediate: true },
);
watch(() => candidate, syncCandidateState, { immediate: true });

// Stages without a page count still show movement: their elapsed time.
const phaseClock = useStageElapsedClock(
    () => (isRunning ? (progress?.phase ?? 'preparing') : null),
    new Set<IPdfOptimizeProgress['phase']>(['preparing', 'compressingImages', 'optimizing', 'validating']),
);
// The engine's last progress event can precede candidate validation and adoption.
const progressPercent = computed(() => Math.max(0, Math.min(99, progress?.percent ?? 0)));
const percentFormat = computed(() => new Intl.NumberFormat(locale.value, { style: 'percent' }));
const progressPercentLabel = computed(() => percentFormat.value.format(progressPercent.value / 100));
const progressStatus = computed(() => {
    if (isCancelling) {
        return t('optimizePdf.cancelling');
    }
    switch (progress?.phase ?? 'preparing') {
        case 'preparing':
            return t('optimizePdf.progress.preparing');
        case 'rendering':
            return t('optimizePdf.progress.rendering');
        case 'assembling':
            return t('optimizePdf.progress.assembling');
        case 'compressingImages':
            return t('optimizePdf.progress.compressingImages');
        case 'optimizing':
            return t('optimizePdf.progress.optimizing');
        case 'validating':
        case 'complete':
            return t('optimizePdf.progress.validating');
    }
});
const progressAnnouncement = computed(() => {
    if (candidate) {
        return t('optimizePdf.ready.title');
    }
    if (!isRunning) {
        return '';
    }
    if (isCancelling) {
        return progressStatus.value;
    }
    // Rendering and assembling interleave on every page. Announce their shared
    // stage and coarse progress, without reading out the ticking clock.
    const stage =
        progress?.phase === 'rendering' || progress?.phase === 'assembling' ? t('pageOps.operationInProgress') : progressStatus.value;
    const decile = Math.floor(progressPercent.value / 10);
    return decile === 0 ? stage : `${stage} ${percentFormat.value.format(decile / 10)}`;
});

function handleSubmit() {
    if (isRunning || isIneligible.value || needsPdfaConsent.value) {
        return;
    }
    draftRequested.value = false;
    emit('submit', currentOptions.value);
}

/** Emitted synchronously, so the browser's picker opens inside this click. */
function handleSaveCopy() {
    if (!isSaving) {
        emit('saveCopy');
    }
}
</script>

<style scoped>
@media (width >= 40rem) {
    :global(.optimize-dialog) {
        max-width: var(--app-optimize-dialog-max-width);
    }
}

.optimize-collapsible {
    display: flex;
    flex-direction: column;
}

.optimize-presets :deep([data-slot='legend']) {
    margin-bottom: var(--app-space-lg);
}

.optimize-presets :deep([data-slot='item']) {
    align-items: flex-start;
    padding: var(--app-space-6xl) var(--app-space-9xl);
}

:where(.optimize-presets) :deep([data-slot='label']) {
    font-weight: 400;
}

.optimize-presets :deep([data-slot='description']) {
    font-size: var(--app-font-size-xs);
    line-height: var(--app-line-height-xs);
}

.optimize-numeric {
    font-variant-numeric: tabular-nums;
}

.optimize-submit {
    justify-content: center;
}

.optimize-submit-content {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: var(--app-space-3xl);
}

.optimize-submit-icon {
    flex-shrink: 0;
    width: var(--app-control-icon-sm);
    height: var(--app-control-icon-sm);
}

.optimize-dialog-body {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-12xl);
    min-inline-size: 0;
}

.optimize-summary {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-xs);
    padding-block-end: var(--app-space-9xl);
    border-block-end: var(--app-hairline-height) solid var(--app-border);
}

.optimize-summary-header {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    justify-content: space-between;
    gap: var(--app-space-xs) var(--app-space-9xl);
    min-inline-size: 0;
}

.optimize-summary-name {
    min-inline-size: 0;
    overflow-wrap: anywhere;
}

.optimize-summary-meta {
    flex-shrink: 0;
    font-variant-numeric: tabular-nums;
}

.optimize-summary-composition {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-sm);
    font-variant-numeric: tabular-nums;
}

.optimize-summary-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex-shrink: 0;
    color: var(--app-text-dimmed);
}

.optimize-dirty-note {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
    margin: 0;
}

.optimize-pdfa-description {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
}

.optimize-pdfa-copy {
    margin: 0;
}

.optimize-presets :deep(.app-choice:has([data-state='checked'])) .optimize-preset-label {
    color: var(--app-text-highlighted);
    font-weight: var(--app-font-weight-semibold);
}

.optimize-preset-label {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    min-inline-size: 0;
    gap: var(--app-space-xs) var(--app-space-lg);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
    color: var(--app-text);
}

.optimize-preset-badge {
    flex-shrink: 0;
}

.optimize-preset-description {
    display: block;
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-text);
    color: var(--app-text-muted);
}

.optimize-guarantee {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
    margin: 0;
}

.optimize-toggle {
    align-self: flex-start;
}

.optimize-toggle:disabled {
    cursor: not-allowed;
    opacity: var(--app-opacity-subtle);
}

.optimize-toggle-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex-shrink: 0;
    color: var(--app-text-dimmed);
}

.optimize-section-content {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-9xl);
    padding-block-start: var(--app-space-9xl);
}

.optimize-custom-settings {
    container-type: inline-size;
    border-block-start: var(--app-hairline-height) solid var(--app-border);
}

.optimize-inspector-row {
    align-items: start;
    min-inline-size: 0;
}

.optimize-inspector-row--centered {
    align-items: center;
}

.optimize-row-label {
    min-inline-size: 0;
    padding-block-start: var(--app-space-sm);
    color: var(--app-text-toned);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    line-height: var(--app-line-height-text);
}

.optimize-inspector-row--centered .optimize-row-label {
    padding-block-start: 0;
}

.optimize-row-control {
    container-type: inline-size;
    display: flex;
    flex-direction: column;
    gap: var(--app-space-sm);
    min-inline-size: 0;
}

.optimize-segmented {
    inline-size: 100%;
}

.optimize-segmented--fluid,
.optimize-segmented--wide {
    display: flex;
}

.optimize-segmented--fluid :deep(.app-segmented-option),
.optimize-segmented--wide :deep(.app-segmented-option) {
    flex: 1 1 auto;
    overflow-wrap: break-word;
}

.optimize-dpi-input {
    inline-size: var(--app-crop-dialog-input-width);
    max-inline-size: 100%;
}

.optimize-row-caption {
    margin: 0;
}

.optimize-quality-control {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: center;
    gap: var(--app-space-9xl);
    min-inline-size: 0;
}

.optimize-quality-slider {
    inline-size: 100%;
}

.optimize-quality-value {
    min-inline-size: var(--app-space-16xl);
    text-align: end;
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    font-variant-numeric: tabular-nums;
    color: var(--app-text);
}

.optimize-quality-value.is-disabled {
    color: var(--app-text-toned);
}

.optimize-advanced-list {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    padding-block-start: var(--app-space-3xs);
    min-inline-size: 0;
}

.optimize-progress {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
}

.optimize-progress-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-9xl);
}

.optimize-ready {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-12xl);
    min-inline-size: 0;
}

.optimize-ready-summary {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
}

.optimize-ready-heading {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
}

.optimize-ready-icon {
    width: var(--app-icon-size-sm);
    height: var(--app-icon-size-sm);
    flex-shrink: 0;
    color: var(--app-success);
}

.optimize-ready-sizes {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-3xl);
}

.optimize-ready-size-values {
    font-size: var(--app-text-size-title-sm);
    font-weight: var(--app-font-weight-semibold);
    font-variant-numeric: tabular-nums;
    color: var(--app-text-highlighted);
}

.optimize-ready-chips {
    display: flex;
    flex-wrap: wrap;
    gap: var(--app-space-sm);
}

.optimize-ready-note {
    margin: 0;
}

.optimize-compare-bar {
    container-type: inline-size;
    display: flex;
    flex-direction: column;
    gap: var(--app-space-sm);
    min-inline-size: 0;
}

.optimize-compare-label {
    font-weight: var(--app-font-weight-medium);
}

.optimize-compare-strip {
    display: flex;
}

.optimize-compare-action {
    flex: 1 1 auto;
    flex-wrap: wrap;
    column-gap: var(--app-space-sm);
    overflow-wrap: break-word;
}

.optimize-compare-action-label {
    min-inline-size: 0;
}

.optimize-preset-result-tag {
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-medium);
    font-variant-numeric: tabular-nums;
    color: var(--app-text-muted);
}

.optimize-compare-action.is-current .optimize-preset-result-tag {
    color: inherit;
}

@container (max-width: 24rem) {
    .optimize-segmented--fluid,
    .optimize-segmented--wide {
        flex-direction: column;
    }

    .optimize-segmented--fluid :deep(.app-segmented-option),
    .optimize-segmented--wide :deep(.app-segmented-option) {
        text-align: start;
    }

    .optimize-segmented--fluid :deep(.app-segmented-option:first-child),
    .optimize-segmented--wide :deep(.app-segmented-option:first-child) {
        border-start-end-radius: calc(var(--app-control-radius) - var(--app-hairline-height));
        border-end-start-radius: 0;
    }

    .optimize-segmented--fluid :deep(.app-segmented-option:last-child),
    .optimize-segmented--wide :deep(.app-segmented-option:last-child) {
        border-start-end-radius: 0;
        border-end-start-radius: calc(var(--app-control-radius) - var(--app-hairline-height));
    }

    .optimize-segmented--fluid :deep(.app-segmented-option + .app-segmented-option),
    .optimize-segmented--wide :deep(.app-segmented-option + .app-segmented-option) {
        border-inline-start: 0;
        border-block-start: var(--app-hairline-height) solid var(--app-field-border);
    }
}

@container (max-width: 34rem) {
    .optimize-compare-strip {
        flex-direction: column;
    }

    .optimize-compare-action {
        justify-content: space-between;
        text-align: start;
    }

    .optimize-compare-action:first-child {
        border-start-end-radius: calc(var(--app-control-radius) - var(--app-hairline-height));
        border-end-start-radius: 0;
    }

    .optimize-compare-action:last-child {
        border-start-end-radius: 0;
        border-end-start-radius: calc(var(--app-control-radius) - var(--app-hairline-height));
    }

    .optimize-compare-action + .optimize-compare-action {
        border-inline-start: 0;
        border-block-start: var(--app-hairline-height) solid var(--app-field-border);
    }
}
</style>
