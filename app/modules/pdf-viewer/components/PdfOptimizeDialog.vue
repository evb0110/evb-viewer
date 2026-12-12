<template>
    <UModal
        v-model:open="open"
        :title="t('optimizePdf.title')"
        :ui="MODAL_UI"
        :dismissible="!isSaving"
        :close="!isSaving"
    >
        <template #description>
            <span class="sr-only">
                {{ t('optimizePdf.dialogDescription') }}
            </span>
        </template>

        <template #body>
            <div
                class="flex flex-col gap-4"
                data-testid="optimize-pdf-dialog"
            >
                <div
                    class="optimize-summary"
                    data-testid="optimize-pdf-summary"
                >
                    <span class="optimize-summary-name">{{ fileName }}</span>
                    <span
                        v-if="inspection.data"
                        class="optimize-summary-meta"
                    >
                        {{ documentFacts }}
                    </span>
                    <span
                        class="optimize-summary-composition"
                        data-testid="optimize-pdf-composition"
                    >
                        <UIcon
                            v-if="inspection.status === 'loading'"
                            name="i-ph-circle-notch"
                            class="optimize-summary-icon animate-spin motion-reduce:animate-none"
                            aria-hidden="true"
                        />
                        {{ compositionSummary }}
                        <UBadge
                            v-if="inspection.data?.isPartial"
                            size="xs"
                            color="neutral"
                            variant="subtle"
                            :title="t('optimizePdf.summary.partialHint')"
                        >
                            {{ t('optimizePdf.summary.partial') }}
                        </UBadge>
                    </span>
                </div>

                <UAlert
                    v-if="inspection.status === 'ineligible'"
                    color="warning"
                    variant="soft"
                    icon="i-ph-warning-circle"
                    :title="t('optimizePdf.ineligible.title')"
                    :description="ineligibleMessage"
                    data-testid="optimize-pdf-ineligible"
                />

                <p
                    v-if="hasUnsavedChanges && !candidate"
                    class="optimize-dirty-note"
                    data-testid="optimize-pdf-dirty-note"
                >
                    <UIcon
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
                    <div class="optimize-ready-heading">
                        <UIcon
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
                        <UBadge
                            color="success"
                            variant="subtle"
                        >
                            {{ t('optimizePdf.ready.reduction', { percent: readySizes.percent }) }}
                        </UBadge>
                    </div>
                    <div
                        v-if="diagnosticChips.length > 0"
                        class="optimize-ready-chips"
                        data-testid="optimize-pdf-diagnostics"
                    >
                        <UBadge
                            v-for="chip in diagnosticChips"
                            :key="chip"
                            size="sm"
                            color="neutral"
                            variant="subtle"
                        >
                            {{ chip }}
                        </UBadge>
                    </div>
                    <p class="optimize-ready-note">
                        {{ t('optimizePdf.ready.switchNote') }}
                    </p>

                    <UAlert
                        v-if="minimalLossySavings"
                        color="info"
                        variant="soft"
                        icon="i-ph-info"
                        :title="t('optimizePdf.ready.minimalLossyTitle')"
                        :description="t('optimizePdf.ready.minimalLossyMessage')"
                        data-testid="optimize-pdf-minimal-savings"
                    >
                        <template
                            v-if="nextStrongerPreset"
                            #actions
                        >
                            <UButton
                                size="xs"
                                color="neutral"
                                variant="outline"
                                :label="t('optimizePdf.ready.tryPreset', { preset: t(`optimizePdf.presets.${nextStrongerPreset}.label`) })"
                                :disabled="isRunning || isSaving"
                                data-testid="optimize-pdf-try-stronger"
                                @click="switchAndRunPreset(nextStrongerPreset)"
                            />
                        </template>
                    </UAlert>

                    <div
                        class="optimize-compare-bar"
                        data-testid="optimize-pdf-compare-presets"
                    >
                        <span class="optimize-field-label">{{ t('optimizePdf.ready.comparePresets') }}</span>
                        <div class="optimize-choice-row">
                            <UButton
                                v-for="option in comparePresetOptions"
                                :key="option.value"
                                class="app-choice-toggle"
                                size="xs"
                                color="neutral"
                                variant="outline"
                                :aria-pressed="candidate.preset === option.value"
                                :disabled="isRunning || isSaving || candidate.preset === option.value"
                                :data-testid="`optimize-pdf-switch-${option.value}`"
                                @click="switchAndRunPreset(option.value)"
                            >
                                {{ option.label }}
                                <span
                                    v-if="presetReductionLabel(option.value)"
                                    class="optimize-preset-result-tag"
                                >
                                    {{ presetReductionLabel(option.value) }}
                                </span>
                            </UButton>
                        </div>
                    </div>

                    <UCollapsible
                        v-if="previewPageNumbers.length > 0"
                        v-model:open="inspectSampleOpen"
                        class="flex flex-col"
                    >
                        <template #default="{ open: isInspectOpen }">
                            <button
                                type="button"
                                class="optimize-toggle"
                                :aria-expanded="isInspectOpen ? 'true' : 'false'"
                                data-testid="optimize-pdf-inspect-toggle"
                            >
                                <UIcon
                                    :name="isInspectOpen ? 'i-ph-caret-down' : 'i-ph-caret-right'"
                                    class="optimize-toggle-icon"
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
                    </UCollapsible>
                </div>

                <template v-else>
                    <URadioGroup
                        v-model="presetSelection"
                        :legend="t('optimizePdf.presetLabel')"
                        :items="presetOptions"
                        value-key="value"
                        variant="card"
                        :ui="radioGroupUi"
                        :disabled="isRunning"
                        data-testid="optimize-pdf-presets"
                    >
                        <template #label="{ item }">
                            <span class="optimize-preset-label">
                                {{ item.label }}
                                <UBadge
                                    v-if="item.value === recommendedPreset"
                                    size="xs"
                                    color="primary"
                                    variant="subtle"
                                    class="optimize-preset-badge"
                                    data-testid="optimize-pdf-recommended"
                                >
                                    {{ t('optimizePdf.recommended') }}
                                </UBadge>
                            </span>
                        </template>
                        <template #description="{ item }">
                            <span class="optimize-preset-description">{{ item.description }}</span>
                        </template>
                    </URadioGroup>

                    <p class="optimize-guarantee">
                        <UIcon
                            name="i-ph-check"
                            class="optimize-summary-icon"
                            aria-hidden="true"
                        />
                        {{ t('optimizePdf.guarantee') }}
                    </p>

                    <UCollapsible
                        v-model:open="customOpen"
                        :unmount-on-hide="false"
                        class="flex flex-col"
                    >
                        <template #default="{ open: isCustomOpen }">
                            <button
                                type="button"
                                class="optimize-toggle"
                                :aria-expanded="isCustomOpen ? 'true' : 'false'"
                                :disabled="isRunning"
                                data-testid="optimize-pdf-custom-toggle"
                            >
                                <UIcon
                                    :name="isCustomOpen ? 'i-ph-caret-down' : 'i-ph-caret-right'"
                                    class="optimize-toggle-icon"
                                />
                                <span>{{ t('optimizePdf.custom.toggle') }}</span>
                                <UBadge
                                    v-if="preset === 'custom'"
                                    size="xs"
                                    color="neutral"
                                    variant="subtle"
                                    data-testid="optimize-pdf-custom-badge"
                                >
                                    {{ t('optimizePdf.custom.badge') }}
                                </UBadge>
                            </button>
                        </template>

                        <template #content>
                            <div
                                class="optimize-section-content"
                                data-testid="optimize-pdf-custom-settings"
                            >
                                <div
                                    v-for="group in choiceGroups"
                                    :key="group.id"
                                    class="optimize-field"
                                >
                                    <span class="optimize-field-label">{{ group.label }}</span>
                                    <div
                                        class="optimize-choice-row"
                                        role="group"
                                        :aria-label="group.label"
                                    >
                                        <UButton
                                            v-for="option in group.options"
                                            :key="option.id"
                                            class="app-choice-toggle"
                                            size="xs"
                                            color="neutral"
                                            variant="outline"
                                            :aria-pressed="option.selected"
                                            :disabled="isRunning || group.disabled"
                                            :data-testid="`optimize-pdf-${group.id}-${option.id}`"
                                            @click="option.select"
                                        >
                                            {{ option.label }}
                                        </UButton>
                                        <UInputNumber
                                            v-if="group.id === 'dpi' && dpiChoice === 'custom'"
                                            :model-value="settings.maxDpi ?? DEFAULT_CUSTOM_DPI"
                                            :min="PDF_OPTIMIZE_DPI_BOUNDS.min"
                                            :max="PDF_OPTIMIZE_DPI_BOUNDS.max"
                                            :step="1"
                                            size="xs"
                                            class="w-24"
                                            :disabled="isRunning || isLosslessMode"
                                            :aria-label="t('optimizePdf.custom.customDpiInput')"
                                            data-testid="optimize-pdf-dpi-input"
                                            @update:model-value="updateCustomDpi"
                                        />
                                    </div>
                                    <span
                                        v-if="group.caption"
                                        class="optimize-field-caption"
                                    >
                                        {{ group.caption }}
                                    </span>
                                </div>

                                <div class="optimize-field">
                                    <span class="optimize-field-label">
                                        {{ t('optimizePdf.custom.quality') }}
                                        <span
                                            class="optimize-quality-value"
                                            data-testid="optimize-pdf-quality-value"
                                        >
                                            {{ settings.jpegQuality }}
                                        </span>
                                    </span>
                                    <USlider
                                        color="primary"
                                        size="sm"
                                        :min="PDF_OPTIMIZE_QUALITY_BOUNDS.min"
                                        :max="PDF_OPTIMIZE_QUALITY_BOUNDS.max"
                                        :step="1"
                                        :model-value="settings.jpegQuality"
                                        :disabled="isRunning || isQualityDisabled"
                                        :aria-label="t('optimizePdf.custom.quality')"
                                        data-testid="optimize-pdf-quality"
                                        @update:model-value="updateQuality"
                                    />
                                </div>

                                <PdfOptimizePreviewCompare
                                    v-if="draft && !isRunning && !isSaving"
                                    :draft="draft"
                                    :draft-uses-saved-revision="hasUnsavedChanges"
                                    data-testid="optimize-pdf-draft"
                                />

                                <div class="optimize-field">
                                    <span class="optimize-field-label">{{ t('optimizePdf.custom.advanced') }}</span>
                                    <UCheckbox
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
                        </template>
                    </UCollapsible>

                    <div
                        v-if="isRunning"
                        class="flex flex-col gap-2"
                        data-testid="optimize-pdf-progress"
                    >
                        <div class="flex items-center justify-between gap-3 text-xs text-muted">
                            <span>
                                {{ progressStatus }}
                                <span
                                    v-if="phaseClock"
                                    class="tabular-nums"
                                    >{{ phaseClock }}</span
                                >
                            </span>
                            <span>{{ progressPercentLabel }}</span>
                        </div>
                        <AppProgressBar :value="progressPercent" />
                    </div>
                </template>

                <UAlert
                    v-if="visibleNotice"
                    :color="visibleNotice.kind === 'notSmaller' ? 'info' : 'warning'"
                    variant="soft"
                    :icon="visibleNotice.kind === 'notSmaller' ? 'i-ph-info' : 'i-ph-warning-circle'"
                    :title="visibleNotice.title"
                    :description="visibleNotice.message"
                    data-testid="optimize-pdf-notice"
                >
                    <template
                        v-if="noticeAction"
                        #actions
                    >
                        <UButton
                            size="xs"
                            color="neutral"
                            variant="outline"
                            :label="noticeAction.label"
                            :disabled="isRunning"
                            data-testid="optimize-pdf-notice-action"
                            @click="applySuggestion(noticeAction.suggestion)"
                        />
                    </template>
                </UAlert>
            </div>
        </template>

        <template #footer>
            <template v-if="candidate">
                <UButton
                    color="neutral"
                    variant="outline"
                    icon="i-ph-sliders-horizontal"
                    :label="t('optimizePdf.adjustAction')"
                    :disabled="isSaving"
                    data-testid="optimize-pdf-adjust"
                    @click="emit('adjust')"
                />
                <UButton
                    color="primary"
                    icon="i-ph-floppy-disk"
                    :label="t('optimizePdf.saveCopyAction')"
                    :loading="isSaving"
                    :disabled="isSaving"
                    :ui="{ leadingIcon: 'motion-reduce:animate-none' }"
                    data-testid="optimize-pdf-save-copy"
                    @click="handleSaveCopy"
                />
            </template>
            <template v-else-if="isRunning">
                <UButton
                    color="neutral"
                    variant="outline"
                    :label="isCancelling ? t('optimizePdf.cancelling') : t('common.cancel')"
                    :disabled="isCancelling"
                    data-testid="optimize-pdf-cancel"
                    @click="emit('cancel')"
                />
                <UButton
                    color="neutral"
                    variant="outline"
                    :label="t('common.hide')"
                    data-testid="optimize-pdf-hide"
                    @click="emit('hide')"
                />
            </template>
            <template v-else>
                <UButton
                    color="neutral"
                    variant="outline"
                    :label="t('common.close')"
                    data-testid="optimize-pdf-close"
                    @click="open = false"
                />
                <UButton
                    color="primary"
                    class="justify-center"
                    :disabled="isIneligible || inspection.status === 'loading'"
                    data-testid="optimize-pdf-submit"
                    @click="handleSubmit"
                >
                    <span class="inline-flex items-center justify-center gap-2">
                        <UIcon
                            name="i-ph-gauge"
                            class="size-4 shrink-0"
                            aria-hidden="true"
                        />
                        <span>{{ t('optimizePdf.optimizeAction') }}</span>
                    </span>
                </UButton>
            </template>
        </template>
    </UModal>
</template>

<script setup lang="ts">
import { assertNever } from '@contracts/assertNever';
import AppProgressBar from '@app/components/AppProgressBar.vue';
import type { IPdfOptimizeDraft, TPdfOptimizeDraftOptions } from '@app/types/pdfOptimizeDraft';
import PdfOptimizePreviewCompare from '@app/modules/pdf-viewer/components/PdfOptimizePreviewCompare.vue';
import { useStageElapsedClock } from '@app/composables/useStageElapsedClock';
import { formatBytes } from '@app/utils/formatters';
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

interface IChoiceOption {
    id: string;
    label: string;
    selected: boolean;
    select: () => void;
}

interface IChoiceGroup {
    id: 'mode' | 'dpi' | 'scale' | 'color' | 'scope';
    label: string;
    caption?: string;
    disabled: boolean;
    options: IChoiceOption[];
}

const open = defineModel<boolean>('open', { required: true });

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
        ineligibleReason: 'signed' | 'encrypted' | 'pdfa' | 'xfa' | null;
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
const presetResults = shallowRef<Partial<Record<TNamedPreset, string>>>({});

const radioGroupUi = {
    fieldset: 'gap-y-2',
    legend: 'mb-0.5 text-xs text-muted font-normal',
    item: 'cursor-pointer items-start',
    label: 'font-normal',
    description: 'text-xs',
} as const;
// One width for the whole session, clamped to the viewport by the theme's
// `w-[calc(100vw-2rem)]`, so neither edge moves when a candidate arrives or a
// section opens; the comparison columns share it inside the scrolling body.
const MODAL_UI = { content: 'sm:max-w-3xl' } as const;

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
const isLosslessMode = computed(() => settings.value.mode === 'lossless');
const isQualityDisabled = computed(() => isLosslessMode.value || settings.value.colorMode === 'blackAndWhite');

function applyPreset(value: TNamedPreset) {
    preset.value = value;
    settings.value = { ...PDF_OPTIMIZE_PRESET_SETTINGS[value] };
    customDpiChosen.value = false;
}

function switchAndRunPreset(value: TNamedPreset) {
    if (isRunning || isSaving || isIneligible.value) {
        return;
    }
    userSelectedPreset = true;
    applyPreset(value);
    emit('submit', { preset: value });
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
    const option = (id: string, label: string, selected: boolean, select: () => void): IChoiceOption => ({
        id,
        label,
        selected,
        select,
    });
    const colorOption = (value: TPdfOptimizeColorMode, label: string) =>
        option(value, label, current.colorMode === value, () => updateSetting('colorMode', value));
    const scopeOption = (value: TPdfOptimizeScope, label: string) =>
        option(value, label, current.scope === value, () => updateSetting('scope', value));
    return [
        {
            id: 'mode',
            label: t('optimizePdf.custom.compression'),
            disabled: false,
            options: [
                option('lossless', t('optimizePdf.custom.modeLossless'), lossless, () => updateSetting('mode', 'lossless')),
                option('lossy', t('optimizePdf.custom.modeLossy'), !lossless, () => updateSetting('mode', 'lossy')),
            ],
        },
        {
            id: 'dpi',
            label: t('optimizePdf.custom.maxDpi'),
            caption: t('optimizePdf.custom.dpiCaption'),
            disabled: lossless,
            options: [
                option('original', t('optimizePdf.custom.keepOriginal'), dpiChoice.value === 'original', () => selectDpi('original')),
                ...DPI_PRESET_CHOICES.map((dpi) =>
                    option(String(dpi), t('optimizePdf.custom.dpiOption', { dpi }), dpiChoice.value === dpi, () => selectDpi(dpi)),
                ),
                option('custom', t('optimizePdf.custom.customDpi'), dpiChoice.value === 'custom', () => selectDpi('custom')),
            ],
        },
        {
            id: 'scale',
            label: t('optimizePdf.custom.imageScale'),
            caption: t('optimizePdf.custom.scaleCaption'),
            disabled: lossless,
            options: SCALE_PRESET_CHOICES.map((scale) => {
                const percent = Math.round(scale * 100);
                return option(
                    String(percent),
                    scale === 1 ? t('optimizePdf.custom.scaleOriginal') : t('optimizePdf.custom.scaleOption', { percent }),
                    Math.abs(current.imageScale - scale) < 0.005,
                    () => updateSetting('imageScale', scale),
                );
            }),
        },
        {
            id: 'color',
            label: t('optimizePdf.custom.color'),
            disabled: lossless,
            options: [
                colorOption('original', t('optimizePdf.custom.colorOriginal')),
                colorOption('grayscale', t('optimizePdf.custom.colorGrayscale')),
                colorOption('blackAndWhite', t('optimizePdf.custom.colorBlackAndWhite')),
            ],
        },
        {
            id: 'scope',
            label: t('optimizePdf.custom.scope'),
            disabled: lossless,
            options: [
                scopeOption('all', t('optimizePdf.custom.scopeAll')),
                scopeOption('embeddedImagesOnly', t('optimizePdf.custom.scopeEmbeddedImagesOnly')),
            ],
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
          }
        : { preset: preset.value },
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
        case 'pdfa':
            return t('optimizePdf.ineligible.pdfa');
        case 'xfa':
            return t('optimizePdf.ineligible.xfa');
        case null:
            return '';
    }
});

const diagnosticChips = computed(() => {
    if (!candidate) {
        return [];
    }
    const diagnostics = candidate.diagnostics;
    const chips: string[] = [];
    if (candidate.optimizedPages) {
        chips.push(t('optimizePdf.ready.pagesOptimized', { count: candidate.optimizedPages }));
    }
    if (!diagnostics) {
        return chips;
    }
    const lossless = diagnostics.losslessJpegStripped + diagnostics.losslessBilevelReencoded;
    if (diagnostics.recompressedImages > 0) {
        chips.push(t('optimizePdf.ready.imagesRecompressed', { count: diagnostics.recompressedImages }));
    }
    if (diagnostics.flateConvertedImages > 0) {
        chips.push(t('optimizePdf.ready.flateConverted', { count: diagnostics.flateConvertedImages }));
    }
    if (lossless > 0) {
        chips.push(t('optimizePdf.ready.losslessOptimized', { count: lossless }));
    }
    if (diagnostics.thumbnailsStripped > 0) {
        chips.push(t('optimizePdf.ready.thumbnailsRemoved', { count: diagnostics.thumbnailsStripped }));
    }
    if (diagnostics.linearizeRequested) {
        chips.push(t('optimizePdf.ready.linearized'));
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
const progressPercent = computed(() => progress?.percent ?? 0);
const progressPercentLabel = computed(() => `${Math.max(0, Math.min(100, progressPercent.value))}%`);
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
            return t('optimizePdf.progress.validating');
        case 'complete':
            return t('optimizePdf.progress.complete');
    }
});

function handleSubmit() {
    if (isRunning || isIneligible.value) {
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
.optimize-summary {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-2xs);
}

.optimize-summary-name {
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-semibold);
    color: var(--ui-text);
    overflow-wrap: anywhere;
}

.optimize-summary-meta {
    font-size: var(--app-text-size-kicker);
    color: var(--ui-text-muted);
}

.optimize-summary-composition {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-sm);
    font-size: var(--app-text-size-kicker);
    color: var(--ui-text-dimmed);
}

.optimize-summary-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex-shrink: 0;
}

.optimize-dirty-note {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
    margin: 0;
    font-size: var(--app-text-size-kicker);
    color: var(--ui-text-muted);
}

.optimize-preset-label {
    display: flex;
    align-items: center;
    min-width: 0;
    gap: var(--app-space-lg);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
    color: var(--ui-text);
}

.optimize-preset-badge {
    flex-shrink: 0;
}

.optimize-preset-description {
    font-size: var(--app-text-size-kicker);
    color: var(--ui-text-muted);
}

.optimize-guarantee {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
    margin: 0;
    font-size: var(--app-text-size-kicker);
    color: var(--ui-text-muted);
}

.optimize-toggle {
    display: flex;
    align-items: center;
    gap: var(--app-space-lg);
    border: none;
    background: transparent;
    padding: var(--app-space-sm) 0;
    color: var(--ui-text);
    cursor: pointer;
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-medium);
}

.optimize-toggle:disabled {
    cursor: default;
    opacity: 0.6;
}

.optimize-toggle-icon {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex-shrink: 0;
    color: var(--ui-text-dimmed);
}

.optimize-section-content {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-xl);
    padding-top: var(--app-space-sm);
}

.optimize-field {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-sm);
}

.optimize-field-label {
    display: flex;
    align-items: center;
    justify-content: space-between;
    font-size: var(--app-text-size-kicker);
    color: var(--ui-text-muted);
}

.optimize-field-caption {
    font-size: var(--app-text-size-kicker);
    color: var(--ui-text-dimmed);
}

.optimize-choice-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-sm);
}

.optimize-quality-value {
    font-variant-numeric: tabular-nums;
    color: var(--ui-text);
}

.optimize-ready {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-lg);
}

.optimize-ready-heading {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-semibold);
    color: var(--ui-text);
}

.optimize-ready-icon {
    width: var(--app-icon-size-sm);
    height: var(--app-icon-size-sm);
    color: var(--ui-success);
}

.optimize-ready-sizes {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-lg);
}

.optimize-ready-size-values {
    font-size: var(--app-text-size-title-sm);
    font-weight: var(--app-font-weight-semibold);
    font-variant-numeric: tabular-nums;
    color: var(--ui-text-highlighted);
}

.optimize-ready-chips {
    display: flex;
    flex-wrap: wrap;
    gap: var(--app-space-sm);
}

.optimize-ready-note {
    margin: 0;
    font-size: var(--app-text-size-kicker);
    color: var(--ui-text-muted);
}

.optimize-compare-bar {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-xs);
}

.optimize-preset-result-tag {
    margin-inline-start: var(--app-space-2xs);
    font-variant-numeric: tabular-nums;
    color: var(--ui-text-muted);
}
</style>
